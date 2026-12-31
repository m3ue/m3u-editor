//! The AIOStreams lookups (`get_aiostreams_catalog`, `get_aiostreams_meta`,
//! `get_aiostreams_streams`, through `aiostreamsAction()` and `AIOStreamsProxyController`'s
//! shared responses): a login's assigned integration's catalog pages, title meta and stream
//! candidates, each candidate swapped for an Xtream playback URL behind a cached token.

use serde_json::{Map, Value, json};

use super::validation::{Rule, failing_fields};
use super::{Context, Reply, features};
use crate::media::aiostreams::{AioStreams, Unreachable, get_owned};
use crate::playlist::output::m3u::Environment;
use crate::proxy::upstream::aiostreams_live_cache_key;
use crate::support::{
    json as php, php_cache,
    url::{path_segment, rawurlencode},
};
use features::Integration;

pub const ACTIONS: [&str; 3] = [
    "get_aiostreams_catalog",
    "get_aiostreams_meta",
    "get_aiostreams_streams",
];

/// `AIOSTREAMS_LIVE_TOKEN_CACHE_HOURS`.
const LIVE_TOKEN_SECONDS: i64 = 24 * 3600;

/// `aiostreamsAction()`.
pub async fn handle(context: &Context, action: &str) -> laravel::Result<Reply> {
    let is_catalog = action == "get_aiostreams_catalog";
    let path_segment: &[Rule] = &[Rule::String, Rule::Regex("/^[^\\/]+$/")];
    let required_segment: &[Rule] = &[Rule::Required, Rule::String, Rule::Regex("/^[^\\/]+$/")];
    let failing = failing_fields(
        &context.input,
        &[
            ("integration_id", &[Rule::Required, Rule::Integer]),
            (
                "type",
                &[Rule::Required, Rule::String, Rule::Regex("/^[A-Za-z0-9_-]+$/")],
            ),
            ("catalog_id", if is_catalog { required_segment } else { path_segment }),
            ("id", if is_catalog { path_segment } else { required_segment }),
            ("skip", &[Rule::Nullable, Rule::Integer, Rule::Min(0.0)]),
            ("search", &[Rule::Nullable, Rule::String, Rule::Max(255.0)]),
            ("genre", &[Rule::Nullable, Rule::String, Rule::Max(255.0)]),
        ],
    );
    if !failing.is_empty() {
        return Ok(Reply::status(
            422,
            json!({ "error": "Invalid parameters", "fields": failing }),
        ));
    }

    let integration_id = context.input.get("integration_id").map_or(0, php::int);
    let Some(integration) = authorized_integration(&context.login, integration_id).await? else {
        return Ok(Reply::error(401, "Unauthorized"));
    };
    let kind = context.input.string("type").unwrap_or_default();
    let input = |key: &str| context.input.get(key).map(php::to_string).unwrap_or_default();
    Ok(match action {
        "get_aiostreams_catalog" => {
            let skip = context.input.get("skip").map_or(0, php::int);
            let filled = |key: &str| context.input.filled(key).then(|| input(key));
            catalog(
                &integration,
                &kind,
                &input("catalog_id"),
                skip,
                filled("search"),
                filled("genre"),
            )
            .await
        }
        "get_aiostreams_meta" => meta(context, &integration, &kind, &input("id")).await,
        _ => streams(context, &integration, &kind, &input("id"), Playback::Xtream).await,
    })
}

/// `AIOStreamsAuthorizationService::authorizedIntegration()`.
pub async fn authorized_integration(
    login: &crate::xtream::Login,
    integration_id: i64,
) -> laravel::Result<Option<Integration>> {
    if !features::aiostreams_config_enabled() {
        return Ok(None);
    }
    let effective = features::effective_playlist(&login.playlist).await?;
    if !features::aiostreams_enabled(effective.as_ref(), login).await? {
        return Ok(None);
    }
    if effective.and_then(|playlist| playlist.aiostreams_integration_id) != Some(integration_id) {
        return Ok(None);
    }
    Ok(Integration::query().find(integration_id).await?.filter(|integration| {
        integration.r#type.as_deref() == Some("aiostreams")
            && integration.enabled == Some(true)
            && integration.manifest_url.is_some()
    }))
}

/// `catalogResponse()`.
pub(crate) async fn catalog(
    integration: &Integration,
    kind: &str,
    catalog_id: &str,
    skip: i64,
    search: Option<String>,
    genre: Option<String>,
) -> Reply {
    let mut extra_parts = Vec::new();
    if skip > 0 {
        extra_parts.push(format!("skip={skip}"));
    }
    if let Some(search) = search {
        extra_parts.push(format!("search={}", rawurlencode(&search)));
    }
    if let Some(genre) = genre {
        extra_parts.push(format!("genre={}", rawurlencode(&genre)));
    }
    let mut path = format!("catalog/{}/{}", path_segment(kind), path_segment(catalog_id));
    if !extra_parts.is_empty() {
        path.push('/');
        path.push_str(&extra_parts.join("&"));
    }
    let key = format!(
        "aiostreams.catalog.{}.{kind}.{catalog_id}.{}",
        integration.id,
        crate::support::hash::md5(&extra_parts.join(","))
    );
    let data = match php_cache::get(&key).await.filter(|cached| !cached.is_null()) {
        Some(cached) => cached,
        None => {
            let base = integration.manifest_base_url().unwrap_or_default();
            let Ok(answer) = get_owned(&format!("{base}/{path}.json"), 20, integration.user_id).await else {
                return Reply::server_error();
            };
            let data = if answer.successful() { answer.json } else { Value::Null };
            php_cache::put(&key, &data, 60).await;
            data
        }
    };
    if data.is_null() {
        return Reply::error(502, "Failed to fetch catalog from AIOStreams");
    }
    Reply::ok(data)
}

/// `metaResponse()`.
pub(crate) async fn meta(context: &Context, integration: &Integration, kind: &str, id: &str) -> Reply {
    let key = format!("aiostreams.meta.{}.{kind}.{id}", integration.id);
    let mut data = match php_cache::get(&key).await.filter(|cached| !cached.is_null()) {
        Some(cached) => cached,
        None => {
            let service = AioStreams::new(integration, &context.settings, context.now);
            let Ok(found) = service.fetch_meta(kind, id).await else {
                return Reply::server_error();
            };
            let found = found.unwrap_or(Value::Null);
            php_cache::put(&key, &found, 300).await;
            found
        }
    };
    if data.is_null() {
        return Reply::error(404, "Meta not found");
    }
    if context.login.playlist.enable_logo_proxy
        && let Some(meta) = data.get_mut("meta").filter(|meta| meta.is_object())
    {
        proxy_meta_images(
            meta,
            &Environment::new(context.root_url.clone(), context.settings.clone()),
        );
    }
    Reply::ok(data)
}

/// `proxyMetaImages()`: the TMDB title logo and cast photos through the logo proxy.
fn proxy_meta_images(meta: &mut Value, environment: &Environment) {
    if let Some(Value::String(logo)) = meta.get("clearlogo") {
        let raster = super::streams::raster_logo_url(logo);
        meta["clearlogo"] = json!(environment.proxy_image_url(Some(&raster), "title_logo"));
    }
    let proxy_member = |member: &mut Value| {
        if let Some(photo) = member.get("photo").filter(|photo| !photo.is_null()) {
            let photo = php::to_string(photo);
            member["photo"] = json!(environment.proxy_image_url(Some(&photo), "photo"));
        }
    };
    match meta.get_mut("cast_list") {
        Some(Value::Array(members)) => members
            .iter_mut()
            .filter(|member| member.is_object())
            .for_each(proxy_member),
        Some(Value::Object(members)) => members
            .values_mut()
            .filter(|member| member.is_object())
            .for_each(proxy_member),
        _ => {}
    }
}

/// `splitStremioId()`: the base id and any trailing `:season:episode`.
fn split_stremio_id(id: &str) -> (String, String) {
    let parts: Vec<&str> = id.split(':').collect();
    let base = parts[..parts.len().min(2)].join(":");
    let suffix = if parts.len() > 2 {
        format!(":{}", parts[2..].join(":"))
    } else {
        String::new()
    };
    (base, suffix)
}

/// How `streamResponse()` hands each candidate back.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Playback {
    /// `generateAioStreamsXtreamPlaybackUrls()`: an Xtream `aio-` stream URL.
    Xtream,
    /// `generateAioStreamsLiveProxyUrls()`: the signed `/aiostreams-media/.../live/` route.
    Live,
}

/// `streamResponse()`.
pub(crate) async fn streams(
    context: &Context,
    integration: &Integration,
    kind: &str,
    id: &str,
    mode: Playback,
) -> Reply {
    let mut resolved = id.to_owned();
    if id.starts_with("tmdb:") {
        let (tmdb_id, suffix) = split_stremio_id(id);
        let key = format!("aiostreams.imdb.{}.{kind}.{tmdb_id}", integration.id);
        let imdb = match php_cache::get(&key).await.filter(|cached| !cached.is_null()) {
            Some(cached) => cached,
            None => {
                let service = AioStreams::new(integration, &context.settings, context.now);
                let found: Result<Option<Value>, Unreachable> = service.fetch_meta(kind, &tmdb_id).await;
                let Ok(found) = found else {
                    return Reply::server_error();
                };
                let imdb = found
                    .as_ref()
                    .and_then(|data| data.get("meta"))
                    .and_then(|meta| meta.get("imdb_id"))
                    .cloned()
                    .unwrap_or(Value::Null);
                php_cache::put(&key, &imdb, 7 * 86_400).await;
                imdb
            }
        };
        if !crate::media::tmdb::matching::empty(Some(&imdb)) {
            resolved = format!("{}{suffix}", php::to_string(&imdb));
        }
    }

    let base = integration.manifest_base_url().unwrap_or_default();
    let Ok(answer) = get_owned(
        &format!("{base}/stream/{}/{}.json", path_segment(kind), path_segment(&resolved)),
        30,
        integration.user_id,
    )
    .await
    else {
        return Reply::server_error();
    };
    if !answer.successful() {
        return Reply::error(502, "Failed to fetch streams from AIOStreams");
    }
    let mut data = answer.json;
    let route_prefix = if kind == "series" { "series" } else { "movie" };
    let (user, pass) = (
        rawurlencode(&context.login.username),
        rawurlencode(&context.login.password),
    );
    let playback = |url: &str, tokens: &mut Vec<(String, String)>| {
        let token = laravel::str::random(40);
        let extension = playback_extension(url);
        tokens.push((aiostreams_live_cache_key(integration.id, &token), url.to_owned()));
        if mode == Playback::Live {
            return live_proxy_url(&context.base_url, integration.id, &token);
        }
        format!(
            "{}/{route_prefix}/{user}/{pass}/aio-{}-{token}.{extension}",
            context.base_url, integration.id
        )
    };
    let mut tokens: Vec<(String, String)> = Vec::new();
    let mut swap = |stream: &mut Value| {
        if let Some(Value::String(url)) = stream.get("url")
            && !url.is_empty()
        {
            let proxied = playback(&url.clone(), &mut tokens);
            stream["url"] = json!(proxied);
        }
    };
    match data.get_mut("streams") {
        Some(Value::Array(streams)) => streams
            .iter_mut()
            .filter(|stream| stream.is_object())
            .for_each(&mut swap),
        Some(Value::Object(streams)) => streams
            .values_mut()
            .filter(|stream| stream.is_object())
            .for_each(&mut swap),
        _ => {}
    }
    for (key, url) in &tokens {
        php_cache::put(key, &json!(url), LIVE_TOKEN_SECONDS).await;
    }
    if data.is_null() {
        data = Value::Object(Map::new());
    }
    Reply::ok(data)
}

/// `storeAioStreamsLiveTokens()` and `generateAioStreamsLiveProxyUrls()` for one resolved
/// URL: a token the signed live route resolves to it for a day, so the URL (often carrying a
/// debrid account's token) never leaves the server, and that route behind `base_url`.
pub(crate) async fn live_playback_url(base_url: &str, integration_id: i64, url: &str) -> String {
    let token = laravel::str::random(40);
    php_cache::put(
        &aiostreams_live_cache_key(integration_id, &token),
        &json!(url),
        LIVE_TOKEN_SECONDS,
    )
    .await;
    live_proxy_url(base_url, integration_id, &token)
}

/// `URL::signedRoute('aiostreams-media.live.stream', [...], absolute: false)` behind
/// `ProxyFacade::getBaseUrl()`.
fn live_proxy_url(base_url: &str, integration_id: i64, token: &str) -> String {
    media_proxy_url(base_url, integration_id, "live", &rawurlencode(token))
}

/// `URL::signedRoute('aiostreams-media.{kind}.stream', [...], absolute: false)` behind a base
/// URL: an AIOStreams item's stream through `MediaServerProxyController`
/// (`generateAioStreamsChannelProxyUrl()` and `generateAioStreamsEpisodeProxyUrl()` for
/// `channel` and `episode`).
pub(crate) fn media_proxy_url(base_url: &str, integration_id: i64, kind: &str, item: &str) -> String {
    let version = crate::config::editor().media_server_url_version();
    let unsigned = format!("/aiostreams-media/{integration_id}/{kind}/{item}/stream?v={version}");
    format!("{base_url}{}", crate::support::url::signed_relative(&unsigned))
}

/// `aioStreamsPlaybackExtension()`: the resolved URL's video extension, else `mkv`.
fn playback_extension(url: &str) -> String {
    let extension = path_extension(url).to_lowercase();
    match extension.as_str() {
        "mkv" | "webm" | "mp4" | "m4v" | "mov" | "avi" | "mpg" | "mpeg" | "ts" | "m2ts" | "mts" | "flv" | "wmv"
        | "3gp" => extension,
        _ => "mkv".into(),
    }
}

/// `pathinfo(parse_url($url, PHP_URL_PATH), PATHINFO_EXTENSION)`.
pub(crate) fn path_extension(url: &str) -> &str {
    let mut rest = url;
    if let Some(colon) = rest.find(':')
        && rest[..colon]
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || matches!(char, '+' | '-' | '.'))
        && colon > 0
    {
        rest = &rest[colon + 1..];
    }
    if let Some(after) = rest.strip_prefix("//") {
        rest = after.find(['/', '?', '#']).map_or("", |end| &after[end..]);
    }
    let path = rest.split(['?', '#']).next().unwrap_or("");
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    name.rfind('.').map_or("", |dot| &name[dot + 1..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_path_extension() {
        assert_eq!(path_extension("https://cdn.test/a/b/movie.MKV?token=x.mp4"), "MKV");
        assert_eq!(path_extension("https://cdn.test/a/b/movie"), "");
        assert_eq!(path_extension("magnet:?xt=urn:btih:abc.mp4"), "");
        assert_eq!(path_extension("https://cdn.test/a.b/c"), "");
        assert_eq!(playback_extension("https://cdn.test/v.mp4#t=1"), "mp4");
        assert_eq!(playback_extension("https://cdn.test/v.php"), "mkv");
    }

    #[test]
    fn splits_stremio_ids() {
        assert_eq!(split_stremio_id("tmdb:1399:1:1"), ("tmdb:1399".into(), ":1:1".into()));
        assert_eq!(split_stremio_id("tmdb:603"), ("tmdb:603".into(), String::new()));
    }
}
