//! Small public routes that serve or point at files: short URLs (the `short-url` package's
//! controller and the editor's `{path?}` suffix), the M3U TV web app (`M3uTvWebAppController`)
//! and cached VOD files (`CachedContentStreamController`).

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use laravel::db::{self, sqlx::Row as _, values};
use laravel::http::{HeaderValue, header};
use laravel::prelude::*;
use laravel::time::Timestamp;
use regex::Regex;
use serde_json::{Map, Value};

use super::media_proxy::serve_local_file;
use super::response::{editor, redirect};
use crate::playlist::output::Kind;
use crate::playlist::output::channels::Sql;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, php_url, storage};

pub(super) fn routes(router: &mut Router) {
    router.get("/s/{key}", |Params(key): Params<String>, request: Request| {
        short_url(request, key, None)
    });
    router.get(
        "/s/{key}/{*path}",
        |Params((key, path)): Params<(String, String)>, request: Request| short_url(request, key, Some(path)),
    );
    router.get("/m3u-tv", |request: Request| web_app(request, String::new()));
    router.get("/m3u-tv/{*path}", |Params(path): Params<String>, request: Request| {
        web_app(request, path)
    });
    router.get(
        "/cached-content/{username}/{password}/{file}",
        |Params((username, password, file)): Params<(String, String, String)>, request: Request| {
            cached_content(request, username, password, file)
        },
    );
}

/// A short URL row.
struct ShortUrl {
    id: i64,
    destination_url: String,
    redirect_status_code: u16,
    single_use: bool,
    forward_query_params: bool,
    track_visits: bool,
    track_ip_address: bool,
    track_referer_url: bool,
    activated_at: Option<Timestamp>,
    deactivated_at: Option<Timestamp>,
}

/// The package's `ShortURLController` (then the editor's suffix): the visit recorded, then a
/// redirect to the destination (with the request's query when the URL forwards it).
async fn short_url(request: Request, key: String, path: Option<String>) -> laravel::Result<Response> {
    static KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9\-]+$").unwrap());
    if !KEY.is_match(&key) {
        return Ok(editor(&request));
    }
    let mut sql = Sql::default();
    sql.push(
        "select id, destination_url, redirect_status_code, single_use, forward_query_params, track_visits, \
         track_ip_address, track_referer_url, activated_at, deactivated_at from short_urls where url_key = ",
    )
    .text(key)
    .push(" limit 1");
    let rows = sql.fetch_all().await?;
    let Some(row) = rows.first() else {
        return Ok(editor(&request));
    };
    let url = ShortUrl {
        id: row.try_get("id")?,
        destination_url: row.try_get("destination_url")?,
        redirect_status_code: u16::try_from(row.try_get::<i32, _>("redirect_status_code")?).unwrap_or(301),
        single_use: row.try_get("single_use")?,
        forward_query_params: row.try_get::<Option<bool>, _>("forward_query_params")?.unwrap_or(false),
        track_visits: row.try_get("track_visits")?,
        track_ip_address: row.try_get::<Option<bool>, _>("track_ip_address")?.unwrap_or(false),
        track_referer_url: row.try_get::<Option<bool>, _>("track_referer_url")?.unwrap_or(false),
        activated_at: crate::playlist::output::channels::wall_clock(row, "activated_at")?,
        deactivated_at: crate::playlist::output::channels::wall_clock(row, "deactivated_at")?,
    };

    let timezone = GeneralSettings::load().await?.timezone();
    let now = app_time::now(&timezone);
    // `Resolver::shouldAllowAccess()`
    let visited = db::table("short_url_visits")
        .filter(db::col("short_url_id").eq(url.id))
        .count()
        .await?;
    if (url.single_use && visited > 0)
        || url.activated_at.is_some_and(|at| now < at)
        || url.deactivated_at.is_some_and(|at| now > at)
    {
        return Ok(editor(&request));
    }

    // `recordVisit()`: tracking is off unless a URL was made with it (the editor never does),
    // and only its address and referer are recorded here
    let stamp = app_time::to_second(now);
    let ip = (url.track_visits && url.track_ip_address).then(|| request.ip().to_string());
    let referer = (url.track_visits && url.track_referer_url)
        .then(|| request.header("referer").map(str::to_owned))
        .flatten();
    db::table("short_url_visits")
        .insert_get_id(
            values! {
                short_url_id: url.id,
                visited_at: stamp,
                ip_address: ip,
                referer_url: referer,
                updated_at: stamp,
                created_at: stamp,
            },
            "id",
        )
        .await?;

    let query = crate::http::input::parse_str(request.uri().query().unwrap_or(""));
    let mut target = url.destination_url.clone();
    if url.forward_query_params && !query.is_empty() {
        let separator = if php_url::query(&target).is_some_and(|query| !query.is_empty()) {
            '&'
        } else {
            '?'
        };
        target = format!("{target}{separator}{}", http_build_query(&query));
    }

    if let Some(path) = path.filter(|path| !path.is_empty() && path != "0") {
        let parts = php_url::parts(&target);
        let mut base = format!(
            "{}://{}",
            parts.scheme.clone().unwrap_or_default(),
            parts.host.clone().unwrap_or_default()
        );
        if let Some(port) = parts.port {
            base.push_str(&format!(":{port}"));
        }
        base.push_str(php_url::path(&target).unwrap_or(""));
        let mut base = format!("{}/{}", base.trim_end_matches('/'), path.trim_start_matches('/'));
        if let Some(query) = php_url::query(&target).filter(|query| !query.is_empty()) {
            base.push('?');
            base.push_str(query);
        }
        target = base;
    }
    let mut response = redirect(&target, None);
    *response.status_mut() = StatusCode::from_u16(url.redirect_status_code).unwrap_or(StatusCode::MOVED_PERMANENTLY);
    Ok(response)
}

/// `http_build_query()` of a parsed query: nested arrays as `a[k]=v`, values `urlencode()`d.
fn http_build_query(query: &Map<String, Value>) -> String {
    fn push(pairs: &mut Vec<String>, key: &str, value: &Value) {
        match value {
            Value::Object(map) => {
                for (inner, value) in map {
                    push(pairs, &format!("{key}[{inner}]"), value);
                }
            }
            Value::Array(items) => {
                for (index, value) in items.iter().enumerate() {
                    push(pairs, &format!("{key}[{index}]"), value);
                }
            }
            Value::Null => {}
            value => pairs.push(format!(
                "{}={}",
                crate::support::url::urlencode(key),
                crate::support::url::urlencode(&crate::support::json::to_string(value))
            )),
        }
    }
    let mut pairs = Vec::new();
    for (key, value) in query {
        push(&mut pairs, key, value);
    }
    pairs.join("&")
}

/// The M3U TV web app's content types by extension (`CONTENT_TYPES`).
fn web_content_type(extension: &str) -> Option<&'static str> {
    Some(match extension {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "wasm" => "application/wasm",
        "json" => "application/json; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "otf" => "font/otf",
        "ttf" => "font/ttf",
        "woff2" => "font/woff2",
        "md" => "text/markdown; charset=utf-8",
        _ => return None,
    })
}

/// `M3uTvWebAppService::servingRoot()`: the installed release, else a build copied into
/// `public/m3u-tv`.
fn web_app_root() -> Option<PathBuf> {
    let root = storage::local_disk()
        .parent()
        .map_or_else(|| PathBuf::from("storage/app"), Path::to_path_buf)
        .join("m3u-tv-web");
    let state = std::fs::read_to_string(root.join("state.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    if let Some(directory) = state
        .as_ref()
        .and_then(|state| state.get("current"))
        .and_then(|current| current.get("directory"))
        .filter(|directory| !directory.is_null())
    {
        let path = root.join("releases").join(crate::support::json::to_string(directory));
        if path.is_dir() && path.join("index.html").is_file() {
            return Some(path);
        }
    }
    let manual = crate::support::version::base_path().join("public").join("m3u-tv");
    manual.join("index.html").is_file().then_some(manual)
}

/// `M3uTvWebAppController`: a file of the web app, with its caching and cross-origin
/// isolation headers.
async fn web_app(request: Request, path: String) -> laravel::Result<Response> {
    let Some(root) = web_app_root() else {
        let mut response =
            Response::new("The M3U TV web app is not installed. An admin can install it from Settings > TV App.")
                .with_status(StatusCode::NOT_FOUND);
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        return Ok(response);
    };
    let relative = path.trim_matches('/');
    let relative = if relative.is_empty() { "index.html" } else { relative };
    let (Ok(root_real), Ok(file)) = (std::fs::canonicalize(&root), std::fs::canonicalize(root.join(relative))) else {
        return Ok(editor(&request));
    };
    if !file.is_file() || !file.starts_with(&root_real) || file == root_real {
        return Ok(editor(&request));
    }

    let name = file.file_name().and_then(|name| name.to_str()).unwrap_or("").to_owned();
    let extension = php_url::extension(&name).to_lowercase();
    static FINGERPRINTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.[0-9a-f]{8,}\.[a-z0-9]+$").unwrap());
    let cache_control = if FINGERPRINTED.is_match(&name) {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let modified = std::fs::metadata(&file)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |at| at.as_secs() as i64);
    let last_modified = crate::media::logo_cache::http_date(modified);

    // `isNotModified()`: an unchanged file since the client's copy
    let not_modified = request
        .header("if-modified-since")
        .is_some_and(|since| since == last_modified);
    let mut response = if not_modified {
        Response::new("").with_status(StatusCode::NOT_MODIFIED)
    } else {
        Response::new(std::fs::read(&file).unwrap_or_default())
    };
    let headers = response.headers_mut();
    let mut set = |name: &'static str, value: &str| {
        if let Ok(value) = HeaderValue::from_str(value) {
            headers.insert(header::HeaderName::from_static(name), value);
        }
    };
    set("cache-control", cache_control);
    set("last-modified", &last_modified);
    if !not_modified {
        set(
            "content-type",
            web_content_type(&extension).unwrap_or("application/octet-stream"),
        );
    }
    if extension == "html" {
        set("cross-origin-opener-policy", "same-origin");
        set("cross-origin-embedder-policy", "credentialless");
    }
    Ok(response)
}

/// `CachedContentStreamController::stream()`: a completed cached file of the login's
/// playlist (or one sharing its cache), served with Range support.
async fn cached_content(
    request: Request,
    username: String,
    password: String,
    file: String,
) -> laravel::Result<Response> {
    // `{uuid}.{format?}`: the uuid runs up to the first dot
    let uuid = file.split_once('.').map_or(file.as_str(), |(uuid, _)| uuid).to_owned();
    if uuid.is_empty() {
        return Ok(editor(&request));
    }
    let now = app_time::instant();
    let Some(playlist) = crate::xtream::login::resolve_credentials(&username, &password, now).await? else {
        return Ok(editor(&request));
    };
    let settings = GeneralSettings::load().await?;
    if !crate::proxy::cached::is_enabled(&settings) || playlist.kind != Kind::Standard {
        return Ok(editor(&request));
    }
    // `uuid` is a Postgres uuid: one that isn't fails the query, as in PHP
    let mut sql = Sql::default();
    sql.push("select disk, file_path from cached_content_files where uuid = cast(")
        .text(uuid)
        .push(" as uuid) and status = ")
        .text("completed")
        .push(" and (playlist_id = ")
        .int(playlist.id)
        .push(" or playlist_id in (select id from playlists where share_cache_across_playlists = ")
        .bool(true)
        .push(" and id != ")
        .int(playlist.id)
        .push(" and user_id = (select user_id from playlists where id = ")
        .int(playlist.id)
        .push("))) limit 1");
    let rows = match sql.fetch_all().await {
        Ok(rows) => rows,
        Err(_) => return Ok(editor(&request)),
    };
    let Some(row) = rows.first() else {
        return Ok(editor(&request));
    };
    let disk: Option<String> = row.try_get("disk")?;
    let file_path: Option<String> = row.try_get("file_path")?;
    let Some(file_path) = file_path.filter(|path| !path.is_empty() && path != "0") else {
        return Ok(editor(&request));
    };
    let Some(root) =
        crate::proxy::cached::disk_root(disk.as_deref().filter(|disk| !disk.is_empty()).unwrap_or("cache"))
    else {
        return Ok(editor(&request));
    };
    let full = root.join(&file_path);
    let size = std::fs::metadata(&full).map(|meta| meta.len()).unwrap_or(0);
    if size < 1 {
        return Ok(editor(&request));
    }
    let mime = match php_url::extension(&file_path).to_lowercase().as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "webm" => "video/webm",
        _ => "video/mp2t",
    };
    Ok(serve_local_file(
        &full.to_string_lossy(),
        size,
        mime,
        php_url::basename(&file_path),
        request.header("range"),
        &[],
    ))
}
