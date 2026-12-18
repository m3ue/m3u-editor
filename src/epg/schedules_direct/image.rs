//! `SchedulesDirectImageProxyController`: a programme image fetched with the EPG's token and
//! kept in the logo cache, with Schedules Direct's not-found, download limit and address
//! block answers remembered so they aren't requested again.

use laravel::http::client;
use laravel::time::ToSpan;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use super::{Client, SdError};
use crate::media::logo_cache::{self, Cache, ImageProfile};
use crate::models::Epg;
use crate::support::php_cache;
use crate::support::settings::GeneralSettings;

/// Set when Schedules Direct blocks this address (5004) after too many not-found requests.
/// The block is per address, so it covers every EPG.
const ADDRESS_BLOCKED_KEY: &str = "sd_image_address_blocked";
/// How long a not-found (5000) image is remembered.
const NOT_FOUND_TTL_DAYS: i64 = 30;

const NO_TOKEN_CODE: i64 = 1004;
const TOKEN_EXPIRED_CODE: i64 = 4006;
const ACCOUNT_EXPIRED_CODE: i64 = 4001;
const IMAGE_NOT_FOUND_CODE: i64 = 5000;
const EXCEED_DOWNLOAD_LIMIT_CODE: i64 = 5002;
const EXCEED_DOWNLOAD_LIMIT_TRIAL_CODE: i64 = 5003;
const IMAGE_ADDRESS_BLOCKED_CODE: i64 = 5004;

/// What the route answers.
pub enum Answer {
    /// A cached file, with the upstream's content type when it was just fetched.
    Image(String, Option<String>),
    Json(u16, Value),
}

/// `proxyImage()`. `version` is the image's `lastUpdate` (the `v` query value): a cached copy
/// older than it is fetched again.
pub async fn proxy(
    settings: &GeneralSettings,
    timezone: &TimeZone,
    epg_uuid: &str,
    image_hash: &str,
    version: Option<&str>,
) -> laravel::Result<Answer> {
    let source_key = logo_cache::schedules_direct_source_key(epg_uuid, image_hash);
    let source_updated_at = version
        .filter(|version| !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit()))
        .map(crate::support::numbers::int);
    let mut stale_copy = None;
    match fetch(
        settings,
        timezone,
        epg_uuid,
        image_hash,
        &source_key,
        source_updated_at,
        &mut stale_copy,
    )
    .await
    {
        Ok(answer) => Ok(answer),
        Err(SdError::RateLimited(limit)) => {
            if let Some(cached) = logo_cache::find_any_copy(&source_key) {
                return Ok(Answer::Image(cached, None));
            }
            let retry_at = limit
                .retry_at
                .to_zoned_datetime(timezone.clone())
                .strftime("%Y-%m-%dT%H:%M:%S%:z")
                .to_string();
            tracing::warn!(
                epg_id = epg_uuid,
                retry_at,
                "SchedulesDirect image proxy skipped during login cooldown"
            );
            Ok(Answer::Json(
                429,
                json!({"error": "SchedulesDirect login limit reached; try again later", "retry_at": retry_at}),
            ))
        }
        Err(SdError::AuthBlocked { .. }) => Ok(match logo_cache::find_any_copy(&source_key) {
            Some(cached) => Answer::Image(cached, None),
            None => Answer::Json(403, json!({"error": "SchedulesDirect login rejected for this account"})),
        }),
        Err(error) => {
            tracing::error!(
                epg_id = epg_uuid,
                image_hash,
                error = error.to_string(),
                "Exception in SchedulesDirect image proxy"
            );
            Ok(match stale_copy {
                Some(stale) => Answer::Image(stale, None),
                None => Answer::Json(500, json!({"error": "Internal server error while proxying image"})),
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn fetch(
    settings: &GeneralSettings,
    timezone: &TimeZone,
    epg_uuid: &str,
    image_hash: &str,
    source_key: &str,
    source_updated_at: Option<i64>,
    stale_copy: &mut Option<String>,
) -> Result<Answer, SdError> {
    let not_found = || Answer::Json(404, json!({"error": "Image not found"}));
    let uuid = laravel::str::Uuid::try_parse(epg_uuid).map_err(|error| SdError::failed(error.to_string()))?;
    let Some(epg) = Epg::query().filter(Epg::uuid_is(&uuid)).first().await? else {
        return Ok(Answer::Json(404, json!({"error": "EPG not found"})));
    };
    if epg.source_type.as_deref() != Some("schedules_direct") {
        return Ok(Answer::Json(400, json!({"error": "EPG does not use SchedulesDirect"})));
    }

    // A cached copy is current unless the image changed upstream since it was stored; a stale
    // copy is still served whenever the image can't be fetched again
    let cache = Cache { settings, timezone };
    let cached_profile = logo_cache::read_metadata(source_key)
        .and_then(|meta| meta.get("profile").map(crate::support::json::to_string))
        .and_then(|name| ImageProfile::from_name(&name));
    let cache_file = cache.find_image(source_key, cached_profile, None);
    if let Some(file) = &cache_file
        && source_updated_at.is_none_or(|updated| !logo_cache::is_older_than(source_key, updated))
    {
        return Ok(Answer::Image(file.clone(), None));
    }
    *stale_copy = cache_file;

    if php_cache::has(ADDRESS_BLOCKED_KEY).await {
        return Ok(cached_copy_or(
            source_key,
            "SchedulesDirect image downloads are blocked for this address; try again later",
        ));
    }
    if php_cache::has(&format!("sd_download_limit_{epg_uuid}")).await {
        return Ok(cached_copy_or(source_key, "Daily image download limit reached"));
    }

    let cache_key = format!("sd_image_{epg_uuid}_{image_hash}");
    let failure = php_cache::get(&cache_key).await;
    if failure
        .as_ref()
        .is_some_and(|failure| failure.get("not_found").is_some_and(|value| !value.is_null()))
    {
        return Ok(stale_copy
            .clone()
            .map_or_else(not_found, |stale| Answer::Image(stale, None)));
    }
    if failure
        .as_ref()
        .is_some_and(|failure| failure.get("download_limit").is_some_and(|value| !value.is_null()))
    {
        return Ok(cached_copy_or(source_key, "Daily image download limit reached"));
    }

    let mut client = Client::new(epg, timezone.clone());
    if !client.has_valid_token() {
        client.authenticate().await?;
        client.refresh().await?;
    }
    let mut response = fetch_image(&client, image_hash).await?;
    let mut error = error_body(&response);
    // An expired (4006) or missing (1004) token: discarded, logged in once, then retried
    if error
        .as_ref()
        .and_then(|data| data.get("code"))
        .and_then(Value::as_i64)
        .is_some_and(|code| code == TOKEN_EXPIRED_CODE || code == NO_TOKEN_CODE)
    {
        let token = client.token();
        client.forget_token(token.as_deref()).await;
        client.refresh().await?;
        client.authenticate().await?;
        client.refresh().await?;
        response = fetch_image(&client, image_hash).await?;
        error = error_body(&response);
    }

    let Some(error) = error else {
        let body = response.bytes().to_vec();
        let content_type = response
            .header("content-type")
            .filter(|kind| !kind.is_empty())
            .unwrap_or("image/jpeg")
            .to_owned();
        // The hash carries no role, so landscape art is a backdrop and the rest a poster
        let profile = logo_cache::dimensions(&body).map(|(width, height)| {
            if width > height {
                ImageProfile::Backdrop
            } else {
                ImageProfile::Poster
            }
        });
        // Every copy of the old version goes, other sizes too
        logo_cache::clear_by_source_key(source_key);
        let file = cache.store_image(source_key, &body, Some(&content_type), profile, source_updated_at);
        tracing::debug!(
            epg_id = epg_uuid,
            image_hash,
            content_type,
            fetched_bytes = body.len(),
            "Successfully proxied SchedulesDirect image"
        );
        return Ok(Answer::Image(file, Some(content_type)));
    };

    let status = response.status().as_u16();
    let code = error.get("code").and_then(Value::as_i64);
    tracing::warn!(
        epg_id = epg_uuid,
        image_hash,
        status,
        sd_code = code,
        response = String::from_utf8_lossy(response.bytes()).into_owned(),
        "Failed to fetch SchedulesDirect image"
    );

    if status == 404 || code == Some(IMAGE_NOT_FOUND_CODE) {
        php_cache::put(&cache_key, &json!({"not_found": true}), NOT_FOUND_TTL_DAYS * 86_400).await;
        return Ok(stale_copy
            .clone()
            .map_or_else(not_found, |stale| Answer::Image(stale, None)));
    }

    // The daily download limit (5002/5003, sent as HTTP 200): remembered for the EPG and the
    // image until the counter resets at 00:00 UTC
    if matches!(
        code,
        Some(EXCEED_DOWNLOAD_LIMIT_CODE | EXCEED_DOWNLOAD_LIMIT_TRIAL_CODE)
    ) {
        let now = laravel::now().timestamp().as_second();
        let until_reset = 86_400 - now.rem_euclid(86_400);
        php_cache::put(
            &format!("sd_download_limit_{epg_uuid}"),
            &Value::Bool(true),
            until_reset,
        )
        .await;
        php_cache::put(&cache_key, &json!({"download_limit": true}), until_reset).await;
        return Ok(cached_copy_or(source_key, "Daily image download limit reached"));
    }

    // An expired account (4001) blocks the account as a login rejection would
    if code == Some(ACCOUNT_EXPIRED_CODE) {
        let data: Map<String, Value> = error.clone();
        let _ = client.reject_login(ACCOUNT_EXPIRED_CODE, &data).await;
    }

    // The address blocked by the load balancer (5004, HTTP 403) for a day
    if code == Some(IMAGE_ADDRESS_BLOCKED_CODE) || (status == 403 && code.is_none()) {
        php_cache::put(ADDRESS_BLOCKED_KEY, &Value::Bool(true), 86_400).await;
        return Ok(cached_copy_or(
            source_key,
            "SchedulesDirect image downloads are blocked for this address; try again later",
        ));
    }

    if let Some(stale) = stale_copy.clone() {
        return Ok(Answer::Image(stale, None));
    }
    let answer_status = if (200..300).contains(&status) { 502 } else { status };
    Ok(Answer::Json(
        answer_status,
        json!({"error": "Failed to fetch image from SchedulesDirect", "status": status}),
    ))
}

async fn fetch_image(client: &Client, image_hash: &str) -> Result<client::Response, SdError> {
    let mut request = client::get(Client::url(&format!("/image/{image_hash}"))).timeout(30.seconds());
    request = request.header("User-Agent", super::client::user_agent());
    request = request.header("token", client.token().unwrap_or_default());
    request.await.map_err(|error| SdError::failed(error.to_string()))
}

/// `errorBody()`: the JSON error of an `/image` answer, `None` when it carried an image. The
/// download limit comes as HTTP 200 with a JSON body, so a 200 is only an image when it isn't
/// JSON.
fn error_body(response: &client::Response) -> Option<Map<String, Value>> {
    let body = response.bytes();
    let head = String::from_utf8_lossy(&body[..body.len().min(16)]);
    let is_json = response.header("content-type").unwrap_or_default().contains("json")
        || head
            .trim_start_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
            .starts_with('{');
    if response.successful() && !is_json {
        return None;
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(data)) => Some(data),
        _ => Some(Map::new()),
    }
}

/// Any cached copy of the image (even one sized for an older setting), else a 429.
fn cached_copy_or(source_key: &str, error: &str) -> Answer {
    match logo_cache::find_any_copy(source_key) {
        Some(cached) => Answer::Image(cached, None),
        None => Answer::Json(429, json!({ "error": error })),
    }
}
