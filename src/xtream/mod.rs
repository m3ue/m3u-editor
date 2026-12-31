//! The Xtream Codes API (`XtreamApiController`): `/player_api.php` (and `/get.php`, which
//! answers the same actions), and `/xmltv.php`.

pub mod aiostreams;
mod categories;
pub mod client_config;
pub(crate) mod dvr;
pub use dvr::{SavingFields, normalize_series_title, saving_rule, used_bytes};
pub use library::{ProxyUrls, channel_proxy_url, get_base_url};
pub(crate) use streams::series_relation as streams_series_relation;
mod dvr_fields;
pub(crate) mod epg;
mod favorites;
pub mod features;
mod info;
pub mod library;
pub mod login;
pub mod manual_progress;
mod panel;
pub(crate) mod requests;
mod series_info;
pub(crate) mod sports;
pub mod stream_id;
mod stream_stats;
pub(crate) mod streams;
pub(crate) mod validation;
pub(crate) mod viewers;
pub use viewers::{RelinkCounts, relink_watch_progress};

use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

pub use login::{AuthMethod, Login};

use crate::http::input::Input;
use crate::support::app_time;
use crate::support::settings::GeneralSettings;

/// `REQUEST_ACTIONS`: the content request actions, which answer in their own error shape.
const REQUEST_ACTIONS: [&str; 5] = [
    "request_search",
    "request_submit",
    "request_history",
    "request_status",
    "request_dismiss",
];

/// The actions `handle_as()` answers itself, besides the DVR, sports and AIOStreams ones.
const CORE_ACTIONS: [&str; 34] = [
    "panel",
    "get_user_info",
    "get_account_info",
    "get_server_info",
    "get_live_streams",
    "get_vod_streams",
    "get_series",
    "get_vod_info",
    "get_series_info",
    "get_actor_filmography",
    "get_short_epg",
    "get_simple_data_table",
    "get_epg_batch",
    "get_viewers",
    "create_viewer",
    "get_progress",
    "update_progress",
    "get_series_progress",
    "get_recently_watched",
    "get_favorites",
    "toggle_favorite",
    "sync_favorites",
    "request_search",
    "request_submit",
    "request_history",
    "request_status",
    "request_dismiss",
    "m3u_editor_register_publisher",
    "m3u_editor_catalog",
    "m3u_editor_sync_result",
    "get_live_categories",
    "get_vod_categories",
    "get_series_categories",
    "m3u_plus",
];

/// Every action there is. One that isn't listed is refused, so the access matrix
/// (`tests/suite/access_matrix.rs`) calls them all.
pub fn actions() -> impl Iterator<Item = &'static str> {
    CORE_ACTIONS
        .into_iter()
        .chain([client_config::ACTION])
        .chain(sports::ACTIONS)
        .chain(aiostreams::ACTIONS)
        .chain(dvr::ACTIONS)
}

/// What an action reads besides the login: the input, settings and clock, and the
/// request's URLs.
pub struct Context {
    pub login: Login,
    pub input: Input,
    pub settings: GeneralSettings,
    pub timezone: TimeZone,
    /// The current instant (`now()`).
    pub now: Timestamp,
    /// `url('')`.
    pub root_url: String,
    /// `ProxyFacade::getBaseUrl()`.
    pub base_url: String,
}

impl Context {
    /// `now()` as the editor writes it into a `timestamp without time zone` column.
    pub fn wall_clock(&self) -> Timestamp {
        app_time::wall_clock(self.now, &self.timezone)
    }

    /// `(string) $request->input('action', 'panel')`.
    pub fn action(&self) -> String {
        self.input.string("action").unwrap_or_else(|| "panel".into())
    }
}

/// A response an action builds: its status, JSON body and extra headers.
#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub body: Value,
    pub headers: Vec<(&'static str, String)>,
    /// Encoded as Laravel renders an exception (`JSON_PRETTY_PRINT`).
    pub pretty: bool,
}

impl Reply {
    pub fn ok(body: Value) -> Self {
        Self::status(200, body)
    }

    pub fn status(status: u16, body: Value) -> Self {
        Self {
            status,
            body,
            headers: Vec::new(),
            pretty: false,
        }
    }

    /// `{"message":"Server Error"}`: an exception the editor doesn't catch, as Laravel
    /// renders it without debug mode.
    pub fn server_error() -> Self {
        Self {
            pretty: true,
            ..Self::status(500, json!({ "message": "Server Error" }))
        }
    }

    pub fn error(status: u16, message: &str) -> Self {
        Self::status(status, json!({ "error": message }))
    }

    pub fn with_header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

/// What `handle()` decided: a JSON reply, a response built whole (a streamed listing), or
/// one of the outputs the playlist serves itself.
pub enum Outcome {
    Reply(Reply),
    Response(laravel::http::Response),
    /// `action=m3u_plus`: the playlist's M3U, for the authenticated playlist.
    M3u(String),
}

/// What a request looks like before it's authenticated.
pub struct Incoming {
    pub input: Input,
    pub root_url: String,
}

/// `handle()`: checks the credentials, then answers the action for the playlist they unlock.
pub async fn handle(incoming: Incoming) -> laravel::Result<Outcome> {
    let Incoming { input, root_url } = incoming;
    let action = input.string("action").unwrap_or_else(|| "panel".into());
    let is_request_action = REQUEST_ACTIONS.contains(&action.as_str());

    if is_request_action {
        let fields = failing_credentials(&input);
        if !fields.is_empty() {
            return Ok(Outcome::Reply(request_validation_error(&fields)));
        }
    }
    if let Some(reply) = credentials_validation(&input) {
        return Ok(Outcome::Reply(reply));
    }

    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let now = app_time::instant();
    let Some(login) = login::authenticate(
        input.get("username"),
        input.get("password"),
        app_time::wall_clock(now, &timezone),
    )
    .await?
    else {
        if is_request_action {
            return Ok(Outcome::Reply(request_error(
                "authentication_failed",
                "The credentials are invalid.",
                401,
            )));
        }
        return Ok(Outcome::Reply(Reply::error(401, "Unauthorized")));
    };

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
    handle_as(context).await
}

/// `handleAs()`: the action, for an authenticated request.
pub async fn handle_as(context: Context) -> laravel::Result<Outcome> {
    let action = context.action();
    let empty_action = !context.input.get("action").is_some_and(crate::support::json::truthy);

    if let Some(reply) = requests::rate_limit(&context, &action).await? {
        return Ok(Outcome::Reply(reply));
    }

    if !empty_action && !actions().any(|known| known == action) {
        return Ok(Outcome::Reply(Reply::error(400, "Invalid action parameter")));
    }

    let reply = match action.as_str() {
        _ if empty_action => panel::panel(&context).await?,
        "panel" | "get_user_info" | "get_account_info" | "get_server_info" => panel::panel(&context).await?,
        "get_live_streams" => return Ok(listing(streams::live(&context).await?)),
        "get_vod_streams" => return Ok(listing(streams::vod(&context).await?)),
        "get_series" => return Ok(listing(streams::series(&context).await?)),
        "get_vod_info" => info::vod(&context).await?,
        "get_series_info" => info::series(&context).await?,
        "get_actor_filmography" => info::filmography(&context).await?,
        "get_short_epg" => epg::short_epg(&context).await?,
        "get_simple_data_table" => epg::simple_data_table(&context).await?,
        "get_epg_batch" => epg::batch(&context).await?,
        "get_viewers" => viewers::viewers(&context).await?,
        "create_viewer" => viewers::create_viewer(&context).await?,
        "get_progress" => viewers::progress(&context).await?,
        "update_progress" => viewers::update_progress(&context).await?,
        "get_series_progress" => viewers::series_progress(&context).await?,
        "get_recently_watched" => viewers::recently_watched(&context).await?,
        "get_favorites" => favorites::favorites(&context).await?,
        "toggle_favorite" => favorites::toggle(&context).await?,
        "sync_favorites" => favorites::sync(&context).await?,
        "request_search" => requests::search(&context).await?,
        "request_submit" => requests::submit(&context).await?,
        "request_history" => requests::history(&context).await?,
        "request_status" => requests::status(&context).await?,
        "request_dismiss" => requests::dismiss(&context).await?,
        "m3u_editor_register_publisher" => library::register_publisher(&context).await?,
        "m3u_editor_catalog" => library::catalog(&context).await?,
        "m3u_editor_sync_result" => library::sync_result(&context).await?,
        action if sports::ACTIONS.contains(&action) => sports::handle(&context, action).await?,
        action if aiostreams::ACTIONS.contains(&action) => aiostreams::handle(&context, action).await?,
        action if dvr::ACTIONS.contains(&action) => dvr::handle(&context, action).await?,
        "get_live_categories" => categories::channel_categories(&context, false).await?,
        "get_vod_categories" => categories::channel_categories(&context, true).await?,
        "get_series_categories" => categories::series_categories(&context).await?,
        "m3u_plus" => return Ok(Outcome::M3u(context.login.playlist.uuid.clone())),
        client_config::ACTION => {
            let row_kinds = match context.input.get("row_kinds") {
                None | Some(Value::Null) => None,
                Some(Value::String(kinds)) => Some(kinds.clone()),
                Some(Value::Number(number)) => Some(number.to_string()),
                Some(Value::Bool(bool)) => Some(if *bool { "1".into() } else { String::new() }),
                Some(_) => {
                    return Err(laravel::Error::msg(
                        "rowKindsFrom(): Argument #1 must be of type ?string",
                    ));
                }
            };
            let profile = client_config::resolve_profile(&context.login).await?;
            let home_screen = client_config::resolve_home_screen(&context.login.playlist).await?;
            Reply::ok(client_config::payload(
                profile.as_ref(),
                home_screen.as_ref(),
                &client_config::row_kinds_from(row_kinds.as_deref()),
            ))
        }
        _ => Reply::error(400, "Invalid action parameter"),
    };
    Ok(Outcome::Reply(reply))
}

fn listing(listing: streams::Listing) -> Outcome {
    match listing {
        streams::Listing::Reply(reply) => Outcome::Reply(reply),
        streams::Listing::Stream(response) => Outcome::Response(response),
    }
}

/// `xmltv.php`: the playlist whose guide the credentials unlock, or the 422/401 reply.
pub async fn guide_login(input: &Input) -> laravel::Result<Result<String, Reply>> {
    if let Some(reply) = credentials_validation(input) {
        return Ok(Err(reply));
    }
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let now = app_time::wall_clock(app_time::instant(), &timezone);
    Ok(
        match login::authenticate(input.get("username"), input.get("password"), now).await? {
            Some(login) => Ok(login.playlist.uuid),
            None => Err(Reply::error(401, "Unauthorized")),
        },
    )
}

/// The credential fields that fail `required|string`, in rule order.
fn failing_credentials(input: &Input) -> Vec<&'static str> {
    ["username", "password"]
        .into_iter()
        .filter(|field| credential_error(input.get(field)).is_some())
        .collect()
}

/// The first failing rule of `required|string` for a value.
fn credential_error(value: Option<&Value>) -> Option<&'static str> {
    match value {
        None | Some(Value::Null) => Some("required"),
        Some(Value::String(text)) if text.trim().is_empty() => Some("required"),
        Some(Value::Array(items)) if items.is_empty() => Some("required"),
        Some(Value::Object(map)) if map.is_empty() => Some("required"),
        Some(Value::String(_)) => None,
        Some(_) => Some("string"),
    }
}

/// `$request->validate(['username' => 'required|string', 'password' => 'required|string'])`:
/// the 422 JSON Laravel renders for these routes, or `None` when both pass.
fn credentials_validation(input: &Input) -> Option<Reply> {
    let mut errors = serde_json::Map::new();
    let mut messages = Vec::new();
    for field in ["username", "password"] {
        if let Some(rule) = credential_error(input.get(field)) {
            let message = match rule {
                "required" => format!("The {field} field is required."),
                _ => format!("The {field} field must be a string."),
            };
            messages.push(message.clone());
            errors.insert(field.into(), json!([message]));
        }
    }
    let first = messages.first()?;
    let more = messages.len() - 1;
    let message = match more {
        0 => first.clone(),
        1 => format!("{first} (and 1 more error)"),
        more => format!("{first} (and {more} more errors)"),
    };
    Some(Reply::status(422, json!({ "message": message, "errors": errors })))
}

/// `requestError()`.
pub fn request_error(code: &str, message: &str, status: u16) -> Reply {
    Reply::status(
        status,
        json!({
            "api_version": 1,
            "error": { "code": code, "message": message },
        }),
    )
}

/// `requestValidationError()`.
pub fn request_validation_error(fields: &[&str]) -> Reply {
    Reply::status(
        422,
        json!({
            "api_version": 1,
            "error": {
                "code": "invalid_request",
                "message": "The request parameters are invalid.",
                "fields": fields,
            },
        }),
    )
}

/// `requestSuccess()`.
pub fn request_success(data: Value, meta: Option<Value>, status: u16) -> Reply {
    let mut payload = json!({ "api_version": 1, "data": data });
    if let Some(meta) = meta.filter(|meta| meta.as_object().is_none_or(|map| !map.is_empty())) {
        payload["meta"] = meta;
    }
    Reply::status(status, payload)
}
