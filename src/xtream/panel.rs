//! `panel`, `get_user_info`, `get_account_info` and `get_server_info` (and a request without
//! an action): the account and server details players show.

use laravel::time::Timestamp;
use serde_json::{Value, json};

use super::{AuthMethod, Context, Reply, client_config, features};
use crate::playlist::output::Kind;
use crate::proxy::client as proxy;
use crate::support::{app_time, json, php_url, version};

pub async fn panel(context: &Context) -> laravel::Result<Reply> {
    let playlist = &context.login.playlist;
    let local_now = context.now.to_zoned_datetime(context.timezone.clone());
    // `$now->copy()->startOfYear()->addYears(1)->timestamp`
    let next_year = local_now
        .date()
        .year()
        .checked_add(1)
        .and_then(|year| {
            laravel::time::civil::date(year, 1, 1)
                .to_zoned_datetime(context.timezone.clone())
                .ok()
        })
        .map_or(0, |start| start.timestamp().as_second());

    let streams_column = playlist.streams.map(i64::from);
    let (expires, mut streams, mut active_connections) = match &playlist.xtream_status {
        Some(status) if json::truthy(status) => {
            let user_info = status.get("user_info").ok_or_else(|| undefined_key("user_info"))?;
            let exp_date = user_info.get("exp_date").ok_or_else(|| undefined_key("exp_date"))?;
            let expires = if json::truthy(exp_date) {
                exp_date.clone()
            } else {
                json!(next_year)
            };
            let streams = if streams_column.unwrap_or(0) == 0 {
                user_info
                    .get("max_connections")
                    .filter(|value| !value.is_null())
                    .cloned()
                    .or_else(|| streams_column.map(Value::from))
                    .unwrap_or(json!(1))
            } else {
                json!(streams_column)
            };
            let active = user_info
                .get("active_cons")
                .filter(|value| !value.is_null())
                .map_or(0, json::int);
            (expires, streams, active)
        }
        _ => (json!(next_year), streams_column.map_or(json!(1), Value::from), 0),
    };
    if let Some(max_connections) = context
        .login
        .playlist_auth
        .as_ref()
        .and_then(|auth| auth.max_connections)
        .filter(|max| *max != 0)
    {
        streams = json!(max_connections);
    }

    let mut output_formats = vec!["m3u8".to_owned(), "ts".to_owned()];
    if playlist.enable_proxy {
        let xtream_config = match playlist.kind {
            Kind::Alias => playlist
                .alias
                .as_ref()
                .and_then(|alias| alias.target_xtream_config.clone()),
            _ => playlist.xtream_config.clone(),
        };
        if let Some(config) = xtream_config.filter(json::truthy) {
            let output = config
                .get("output")
                .filter(|value| !value.is_null())
                .map_or_else(|| "ts".to_owned(), json::to_string);
            output_formats = if output == "hls" {
                vec!["m3u8".into()]
            } else {
                vec![output]
            };
        }
        active_connections = proxy::playlist_active_streams(&playlist.uuid).await;
    }

    // `empty($expDate)`: the default expiry, as it came (a provider's string stays one)
    let exp_date = match resolve_exp_date(context).await? {
        0 => json::to_string(&expires),
        exp_date => exp_date.to_string(),
    };

    let message = context.settings.string("xtream_api_message").unwrap_or_default();
    let created_at = playlist
        .owner
        .as_ref()
        .and_then(|owner| owner.created_at)
        .map_or(context.now.as_second(), |created| {
            app_time::from_wall_clock(created, &context.timezone).as_second()
        });

    let user_info = json!({
        "username": context.login.username,
        "password": context.login.password,
        "message": message,
        "auth": 1,
        "status": "Active",
        "exp_date": exp_date,
        "is_trial": "0",
        "active_cons": active_connections.to_string(),
        "created_at": created_at.to_string(),
        "max_connections": json::to_string(&streams),
        "allowed_output_formats": output_formats,
    });

    let parts = php_url::parts(&context.base_url);
    let scheme = parts.scheme.unwrap_or_else(|| "http".into());
    let host = parts.host;
    let mut port = parts.port.map_or_else(|| "80".to_owned(), |port| port.to_string());
    let details = context.settings.value("xtream_api_details");
    if let Some(value) = details
        .and_then(|details| details.get("http_port"))
        .filter(|value| !value.is_null())
    {
        port = json::to_string(value);
    }
    let https_port = details
        .and_then(|details| details.get("https_port"))
        .filter(|value| !value.is_null())
        .map_or_else(|| "443".to_owned(), json::to_string);

    let server_info = json!({
        "url": host,
        "port": port,
        "https_port": https_port,
        "server_protocol": scheme,
        "rtmp_port": "8001",
        "timestamp_now": context.now.as_second(),
        "time_now": local_now.strftime("%Y-%m-%d %H:%M:%S").to_string(),
        "timezone": context.settings.timezone_name(),
        "process": true,
    });

    let mut payload = json!({
        "user_info": user_info,
        "server_info": server_info,
    });
    if context.settings.bool("app_output_enabled", true) {
        payload["m3u_editor"] = m3u_editor(context).await?;
    }
    Ok(Reply::ok(payload))
}

/// `PlaylistService::resolveXtreamExpDate()`: a Playlist Auth's (or, for the owner's login,
/// a Playlist Auth with the same credentials') or an alias's expiry, else 0.
async fn resolve_exp_date(context: &Context) -> laravel::Result<i64> {
    let login = &context.login;
    let expiry: Option<Timestamp> = match login.method {
        AuthMethod::PlaylistAuth | AuthMethod::OwnerAuth => {
            if login.username.is_empty() || login.password.is_empty() || login.username == "0" || login.password == "0"
            {
                None
            } else {
                crate::models::PlaylistAuth::query()
                    .filter(
                        crate::models::PlaylistAuth::username.eq(login.username.as_str())
                            & crate::models::PlaylistAuth::password.eq(login.password.as_str())
                            & crate::models::PlaylistAuth::enabled.eq(true),
                    )
                    .first()
                    .await?
                    .and_then(|auth| auth.expires_at)
            }
        }
        AuthMethod::AliasAuth => login.playlist.alias.as_ref().and_then(|alias| alias.expires_at),
    };
    Ok(expiry.map_or(0, |expiry| {
        app_time::from_wall_clock(expiry, &context.timezone).as_second()
    }))
}

/// PHP's "Undefined array key" warning, which Laravel turns into a 500.
fn undefined_key(key: &str) -> laravel::Error {
    laravel::Error::msg(format!("Undefined array key \"{key}\""))
}

/// `resolveM3uEditorFeatures()`.
pub async fn resolve_features(
    context: &Context,
    effective: Option<&crate::playlist::output::Playlist>,
) -> laravel::Result<Vec<&'static str>> {
    let login = &context.login;
    let mut features = vec!["viewers", "progress"];
    if features::dvr_granted(effective, login).await? {
        features.push("dvr");
    }
    if features::requests_enabled(effective, login).await? {
        features.push("requests");
    }
    if features::aiostreams_enabled(effective, login).await? {
        features.push("aiostreams");
    }
    if features::proxy_feature(login) {
        features.push("proxy");
    }
    if super::sports::is_enabled(&context.settings) {
        features.push("sports");
    }
    Ok(features)
}

/// The `m3u_editor` payload M3U TV reads: the version, the features this login may use and
/// how to call each.
async fn m3u_editor(context: &Context) -> laravel::Result<Value> {
    let login = &context.login;
    let effective = features::effective_playlist(&login.playlist).await?;
    let features = resolve_features(context, effective.as_ref()).await?;
    let aiostreams = features::aiostreams_data(effective.as_ref(), &features).await?;

    let mut payload = json!({
        "version": version::version(),
        "features": features,
    });

    if features.contains(&"requests") {
        // `authorizedRequestPlaylist()`: the requests gate passed, so the effective playlist
        let content_types = match effective.as_ref() {
            Some(playlist) => features::request_content_types(playlist).await?,
            None => Vec::new(),
        };
        let auto_approve = login
            .playlist_auth
            .as_ref()
            .and_then(|auth| auth.auto_approve_requests)
            .unwrap_or(false);
        payload["requests"] = json!({
            "api_version": 1,
            "actions": {
                "search": "request_search",
                "submit": "request_submit",
                "history": "request_history",
                "status": "request_status",
                "dismiss": "request_dismiss",
            },
            "content_types": content_types,
            "approval_behavior": if auto_approve { "auto_approval" } else { "pending_approval" },
            "error_codes": [
                "invalid_request",
                "authentication_failed",
                "request_access_denied",
                "rate_limited",
                "providers_unavailable",
                "provider_unavailable",
                "submission_failed",
                "invalid_integration",
                "invalid_seasons",
                "not_found",
                "already_requested",
                "already_available",
                "request_not_found",
                "request_not_dismissible",
            ],
        });
    }

    if !aiostreams.is_empty() {
        payload["aiostreams"] = json!(aiostreams);
    }

    if features.contains(&"sports") {
        payload["sports"] = super::sports::capability(&context.settings).await?;
    }

    if let Some(proxy) = features::proxy_data(login, &features).await? {
        payload["proxy"] = proxy;
    }

    if features::library_publishing(effective.as_ref(), login).await? {
        payload["library_publishing"] = json!({
            "api_version": 1,
            "actions": {
                "register_publisher": "m3u_editor_register_publisher",
                "catalog": "m3u_editor_catalog",
                "sync_result": "m3u_editor_sync_result",
            },
            "snapshot_mode": "full",
            "features": ["library_mappings", "variants", "provider_failover", "local_nfo", "revision_metadata"],
        });
    }

    if let Some(auth) = login.playlist_auth.as_ref() {
        payload["watch_history"] = json!(watch_history(auth.id).await?);
    }

    let profile = client_config::resolve_profile(login).await?;
    let home_screen = client_config::resolve_home_screen(&login.playlist).await?;
    payload["client_config"] = client_config::capability(profile.as_ref(), home_screen.as_ref());

    Ok(payload)
}

/// The Trakt, SIMKL and MDBList accounts the server sends this login's progress to.
async fn watch_history(playlist_auth_id: i64) -> laravel::Result<Vec<Value>> {
    #[derive(laravel::db::FromRow)]
    struct Row {
        provider: Option<String>,
        account_name: Option<String>,
    }
    let rows: Vec<Row> = laravel::db::table("watch_history_integrations")
        .join(
            "playlist_auth_watch_history_integration",
            laravel::db::col("watch_history_integrations.id").eq(laravel::db::col(
                "playlist_auth_watch_history_integration.watch_history_integration_id",
            )),
        )
        .filter(
            laravel::db::col("playlist_auth_watch_history_integration.playlist_auth_id").eq(playlist_auth_id)
                & laravel::db::col("watch_history_integrations.enabled").eq(true)
                & laravel::db::col("watch_history_integrations.push_progress").eq(true)
                & laravel::db::col("watch_history_integrations.access_token").is_not_null(),
        )
        .select([
            "watch_history_integrations.provider",
            "watch_history_integrations.account_name",
        ])
        .get()
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| json!({ "provider": row.provider, "account": row.account_name }))
        .collect())
}
