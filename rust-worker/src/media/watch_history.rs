//! Watch history accounts (Trakt, SIMKL and MDBList): scrobbling a viewer's progress as it's
//! recorded (`WatchHistoryScrobbler`), and reading or adding an account's history
//! (`WatchHistoryClient` and its three services). Signing in, testing and revoking an account
//! are the Watch Tracking page's (`ui::proxy::watch_tracking`).

use laravel::crypt;
use laravel::http::client::{self, PendingRequest, Response};
use laravel::model::{create, update};
use laravel::numeric::Decimal;
use laravel::time::tz::TimeZone;
use laravel::time::{Timestamp, ToSpan};
use serde_json::{Map, Value, json};

use crate::models::{
    Channel, Episode, Series, ViewerWatchProgress, WatchHistoryIntegration, WatchHistoryProvider, WatchHistorySyncState,
};
use crate::support::{app_time, json as php, lang};

/// `WatchHistoryScrobbler::QUIET_SECONDS`: how long a progress row must go without a save
/// before it's pushed.
pub const QUIET_SECONDS: i64 = 60;

/// `MIN_PROGRESS_CHANGE`: progress changes smaller than this (in percent) aren't re-sent.
const MIN_PROGRESS_CHANGE: f64 = 1.0;

/// `SimklClient::WRITE_LOCK_SECONDS`: SIMKL's per-user write lock is 20 seconds.
pub const SIMKL_WRITE_LOCK_SECONDS: i64 = 21;

/// `WatchHistoryException`: why a request to the service failed, and when it can be sent
/// again (`retry_after`). `signed_out` when the account was signed out over it.
#[derive(Debug, Clone)]
pub struct Failure {
    pub message: String,
    pub retry_after: Option<i64>,
    pub signed_out: bool,
}

impl Failure {
    fn new(message: impl Into<String>, retry_after: Option<i64>) -> Self {
        Self {
            message: message.into(),
            retry_after,
            signed_out: false,
        }
    }
}

/// A service's refusal, or the app's own error (the database, a token that won't decrypt).
#[derive(Debug)]
pub enum Error {
    Remote(Failure),
    App(laravel::Error),
}

impl From<laravel::Error> for Error {
    fn from(error: laravel::Error) -> Self {
        Self::App(error)
    }
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        Self::Remote(failure)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Remote(failure) => f.write_str(&failure.message),
            Self::App(error) => write!(f, "{error}"),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// `WatchHistoryItem`: how the services identify a movie, or an episode by its show's ids.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub is_episode: bool,
    /// The movie's ids, or the show's: `tmdb` (int), `imdb` (`tt...`) and `tvdb` (int).
    pub ids: Map<String, Value>,
    pub title: Option<String>,
    pub year: Option<i64>,
    pub season: Option<i64>,
    pub episode: Option<i64>,
    /// 0 to 100.
    pub progress: Option<f64>,
    /// The instant it was watched (or paused).
    pub watched_at: Option<Timestamp>,
}

impl Item {
    fn kind(&self) -> &'static str {
        if self.is_episode { "episode" } else { "movie" }
    }

    /// `withProgress()`.
    pub fn with_progress(&self, progress: f64) -> Self {
        Self {
            progress: Some(progress),
            ..self.clone()
        }
    }

    /// `normalizeIds()`: only the ids both services match on, typed the way they expect them
    /// (SIMKL returns tmdb and tvdb ids as strings).
    pub fn normalize_ids(tmdb: Option<&Value>, imdb: Option<&Value>, tvdb: Option<&Value>) -> Map<String, Value> {
        let mut ids = Map::new();
        let tmdb = tmdb.map_or(0, php::int);
        if tmdb > 0 {
            ids.insert("tmdb".into(), json!(tmdb));
        }
        let imdb = imdb.map(php::to_string).unwrap_or_default();
        if imdb.starts_with("tt") {
            ids.insert("imdb".into(), json!(imdb));
        }
        let tvdb = tvdb.map_or(0, php::int);
        if tvdb > 0 {
            ids.insert("tvdb".into(), json!(tvdb));
        }
        ids
    }

    /// `toScrobblePayload()`: the `movie`, or `show` and `episode`, part of a scrobble body.
    fn scrobble_payload(&self) -> Map<String, Value> {
        let mut media = Map::new();
        if let Some(title) = &self.title {
            media.insert("title".into(), json!(title));
        }
        if let Some(year) = self.year {
            media.insert("year".into(), json!(year));
        }
        if !self.ids.is_empty() {
            media.insert("ids".into(), Value::Object(self.ids.clone()));
        }
        let mut payload = Map::new();
        if self.is_episode {
            payload.insert("show".into(), Value::Object(media));
            payload.insert("episode".into(), json!({"season": self.season, "number": self.episode}));
        } else {
            payload.insert("movie".into(), Value::Object(media));
        }
        payload
    }

    /// `matchKeys()`: keys equal for the same title however it was identified.
    pub fn match_keys(&self) -> Vec<String> {
        let suffix = if self.is_episode {
            format!(
                ":{}:{}",
                self.season.map(|n| n.to_string()).unwrap_or_default(),
                self.episode.map(|n| n.to_string()).unwrap_or_default()
            )
        } else {
            String::new()
        };
        self.ids
            .iter()
            .map(|(source, id)| format!("{}:{source}:{}{suffix}", self.kind(), php::to_string(id)))
            .collect()
    }

    /// `itemFromRemote()`: `None` when the service gave no id the other side can match.
    fn from_remote(
        is_episode: bool,
        media: &Value,
        season: Option<i64>,
        episode: Option<i64>,
        progress: Option<f64>,
        watched_at: Option<&Value>,
    ) -> Option<Self> {
        let ids = &media["ids"];
        let ids = Self::normalize_ids(ids.get("tmdb"), ids.get("imdb"), ids.get("tvdb"));
        if ids.is_empty() {
            return None;
        }
        let title = media.get("title").filter(|title| !title.is_null()).map(php::to_string);
        let year = media.get("year").filter(|year| !year.is_null()).map(php::int);
        Some(Self {
            is_episode,
            ids,
            title,
            year,
            season,
            episode,
            progress,
            watched_at: watched_at
                .filter(|at| php::truthy(at))
                .and_then(|at| parse_instant(&php::to_string(at))),
        })
    }
}

/// `now()->parse($at)`: an instant with its offset, else a wall-clock time in the app timezone.
fn parse_instant(text: &str) -> Option<Timestamp> {
    if let Ok(at) = text.parse::<Timestamp>() {
        return Some(at);
    }
    let civil: laravel::time::civil::DateTime = text.parse().ok()?;
    civil
        .to_zoned_datetime(app_time::timezone(None))
        .ok()
        .map(|zoned| zoned.timestamp())
}

/// `toIso8601ZuluString()`.
fn zulu(at: Timestamp) -> String {
    at.to_zoned_datetime(TimeZone::UTC)
        .strftime("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

/// A JSON list's items, or an object's values (PHP's `foreach` over a decoded array).
fn entries(value: Option<&Value>) -> Vec<&Value> {
    match value {
        Some(Value::Array(items)) => items.iter().collect(),
        Some(Value::Object(map)) => map.values().collect(),
        _ => Vec::new(),
    }
}

/// `(int) ($value ?? 0)`.
fn int_or_zero(value: Option<&Value>) -> i64 {
    value.filter(|value| !value.is_null()).map_or(0, php::int)
}

/// `$response->header($name)` as `(int)` reads it: 0 when missing or not a number.
fn header_int(response: &Response, name: &str) -> i64 {
    response
        .header(name)
        .map_or(0, |value| crate::support::numbers::int(value.trim()))
}

/// One service's API for one account (`WatchHistoryClient::make()`).
pub struct Client {
    integration: WatchHistoryIntegration,
    provider: WatchHistoryProvider,
    timezone: TimeZone,
}

/// How a request's body goes out.
enum Body {
    Json(Value),
    Form(Vec<(&'static str, String)>),
    Query(Vec<(String, String)>),
}

impl Client {
    /// `None` for a provider the editor doesn't know.
    pub fn new(integration: WatchHistoryIntegration, timezone: TimeZone) -> Option<Self> {
        let provider = integration.provider_kind()?;
        Some(Self {
            integration,
            provider,
            timezone,
        })
    }

    pub fn integration(&self) -> &WatchHistoryIntegration {
        &self.integration
    }

    pub fn provider(&self) -> WatchHistoryProvider {
        self.provider
    }

    fn label(&self) -> &'static str {
        self.provider.label()
    }

    fn client_id(&self) -> String {
        crate::config::editor().watch_history_client_id(self.provider)
    }

    fn now(&self) -> Timestamp {
        app_time::now(&self.timezone)
    }

    /// `http()`: a request to the service's API, authenticated when a token is given.
    fn request(&self, post: bool, path: &str, token: Option<&str>) -> PendingRequest {
        let (base, timeout) = match self.provider {
            WatchHistoryProvider::Trakt => ("https://api.trakt.tv", 30),
            WatchHistoryProvider::Simkl => ("https://api.simkl.com", 60),
            WatchHistoryProvider::Mdblist => ("https://api.mdblist.com", 30),
        };
        let url = format!("{base}{path}");
        let mut request = if post { client::post(url) } else { client::get(url) }
            .accept_json()
            .timeout(timeout.seconds())
            .user_agent(format!("M3U-Editor/{}", crate::support::version::version()));
        match self.provider {
            WatchHistoryProvider::Trakt => {
                request = request
                    .header("trakt-api-version", "2")
                    .header("trakt-api-key", self.client_id());
            }
            WatchHistoryProvider::Simkl => {
                request = request.query([
                    ("client_id", self.client_id()),
                    ("app-name", "m3u-editor".to_owned()),
                    ("app-version", crate::support::version::version()),
                ]);
            }
            WatchHistoryProvider::Mdblist => {}
        }
        match token {
            Some(token) => request.token(token),
            None => request,
        }
    }

    async fn send(
        &self,
        post: bool,
        path: &str,
        token: Option<&str>,
        body: &Body,
    ) -> std::result::Result<Response, Failure> {
        let request = self.request(post, path, token);
        let request = match body {
            Body::Json(body) => request.json(body),
            Body::Form(fields) => request.form(fields),
            Body::Query(pairs) => request.query(pairs),
        };
        // A connection that failed can be tried again in a minute
        request.await.map_err(|error| Failure::new(error.to_string(), Some(60)))
    }

    /// The saved access token (`$integration->access_token`), decrypted.
    fn access_token(&self) -> Result<Option<String>> {
        Ok(
            match self
                .integration
                .access_token
                .as_deref()
                .filter(|token| !token.is_empty())
            {
                Some(token) => Some(crypt::decrypt_string(token)?),
                None => None,
            },
        )
    }

    fn refresh_token(&self) -> Result<Option<String>> {
        Ok(
            match self
                .integration
                .refresh_token
                .as_deref()
                .filter(|token| !token.is_empty())
            {
                Some(token) => Some(crypt::decrypt_string(token)?).filter(|token| !token.is_empty()),
                None => None,
            },
        )
    }

    /// `authorized()`: the request sent as the account, refreshing and retrying once on a 401.
    async fn authorized(&mut self, post: bool, path: &str, body: Body) -> Result<Response> {
        self.ensure_fresh_token().await?;
        let token = self.access_token()?.unwrap_or_default();
        let mut response = self.send(post, path, Some(&token), &body).await?;
        if response.status().as_u16() == 401 {
            self.refresh_tokens().await?;
            let token = self.access_token()?.unwrap_or_default();
            response = self.send(post, path, Some(&token), &body).await?;
        }
        if response.status().as_u16() == 401 {
            return Err(self.sign_out_rejected().await);
        }
        Ok(response)
    }

    /// `ensureFreshToken()`: an access token about to expire is refreshed first.
    async fn ensure_fresh_token(&mut self) -> Result<()> {
        if self.access_token()?.is_none() {
            return Err(Failure {
                message: lang::get("This account is not connected."),
                retry_after: None,
                signed_out: true,
            }
            .into());
        }
        let soon = self.now().as_second() + 5 * 60;
        if self
            .integration
            .token_expires_at
            .is_some_and(|expires_at| expires_at.as_second() <= soon)
        {
            self.refresh_tokens().await?;
        }
        Ok(())
    }

    /// `refreshTokens()`.
    async fn refresh_tokens(&mut self) -> Result<()> {
        let Some(refresh_token) = self.refresh_token()? else {
            let reason = lang::get(&format!(
                "{} has no refresh token saved. Reconnect the account.",
                self.label()
            ));
            return Err(self.sign_out(reason).await);
        };
        let client_id = self.client_id();
        let (path, body) = match self.provider {
            WatchHistoryProvider::Trakt => (
                "/oauth/token",
                Body::Json(json!({
                    "refresh_token": refresh_token,
                    "client_id": client_id,
                    "grant_type": "refresh_token",
                })),
            ),
            WatchHistoryProvider::Simkl => (
                "/oauth2/token",
                Body::Form(vec![
                    ("grant_type", "refresh_token".to_owned()),
                    ("client_id", client_id),
                    ("refresh_token", refresh_token),
                ]),
            ),
            WatchHistoryProvider::Mdblist => (
                "/oauth/token/",
                Body::Form(vec![
                    ("grant_type", "refresh_token".to_owned()),
                    ("client_id", client_id),
                    ("refresh_token", refresh_token),
                ]),
            ),
        };
        let response = self.send(true, path, None, &body).await?;
        self.handle_refresh_response(&response).await
    }

    /// `DEFAULT_TOKEN_LIFETIME`: used when a token response omits `expires_in`.
    fn default_token_lifetime(&self) -> i64 {
        match self.provider {
            WatchHistoryProvider::Trakt => 86_400,
            WatchHistoryProvider::Simkl => 604_800,
            WatchHistoryProvider::Mdblist => 2_592_000,
        }
    }

    /// `handleRefreshResponse()`: new tokens saved, or the account signed out when the
    /// service rejected the refresh token. Anything else keeps the session for a later try.
    async fn handle_refresh_response(&mut self, response: &Response) -> Result<()> {
        if response.successful() {
            let data: Value = response.json().unwrap_or(Value::Null);
            return self.save_tokens(&data).await;
        }
        let status = response.status().as_u16();
        if matches!(status, 400 | 401 | 403) {
            return Err(self.sign_out_rejected().await);
        }
        Err(Failure::new(
            lang::trans(
                ":provider could not refresh the sign-in (HTTP :status).",
                &[("provider", &self.label()), ("status", &status)],
            ),
            Some(300),
        )
        .into())
    }

    /// `saveTokens()`.
    async fn save_tokens(&mut self, data: &Value) -> Result<()> {
        let access_token = data.get("access_token").map(php::to_string).unwrap_or_default();
        if access_token.is_empty() {
            return Err(Failure::new(lang::get("The sign-in response had no access token."), None).into());
        }
        let refresh_token = match data.get("refresh_token").filter(|token| php::filled(token)) {
            Some(token) => Some(crypt::encrypt_string(&php::to_string(token))?),
            None => self.integration.refresh_token.clone(),
        };
        let lifetime = data
            .get("expires_in")
            .filter(|value| !value.is_null())
            .map_or(self.default_token_lifetime(), php::int);
        let now = self.now();
        let expires_at = Timestamp::from_second(now.as_second() + lifetime).ok();
        let access_token = Some(crypt::encrypt_string(&access_token)?);
        update!(WatchHistoryIntegration::query().filter(WatchHistoryIntegration::id.eq(self.integration.id)) {
            access_token: access_token.clone(),
            refresh_token: refresh_token.clone(),
            token_expires_at: expires_at,
            last_error: None,
            updated_at: Some(now),
        })
        .await?;
        self.integration.access_token = access_token;
        self.integration.refresh_token = refresh_token;
        self.integration.token_expires_at = expires_at;
        self.integration.last_error = None;
        Ok(())
    }

    /// `signOut()`: `markSignedOut()`, keeping the row and its Playlist Auths for a reconnect.
    async fn sign_out(&mut self, reason: String) -> Error {
        let now = self.now();
        let saved =
            update!(WatchHistoryIntegration::query().filter(WatchHistoryIntegration::id.eq(self.integration.id)) {
                access_token: None,
                refresh_token: None,
                token_expires_at: None,
                last_error: Some(reason.clone()),
                updated_at: Some(now),
            })
            .await;
        if let Err(error) = saved {
            return error.into();
        }
        self.integration.access_token = None;
        self.integration.refresh_token = None;
        self.integration.token_expires_at = None;
        self.integration.last_error = Some(reason.clone());
        Failure {
            message: reason,
            retry_after: None,
            signed_out: true,
        }
        .into()
    }

    async fn sign_out_rejected(&mut self) -> Error {
        let reason = lang::trans(
            ":provider rejected the saved sign-in. Reconnect the account.",
            &[("provider", &self.label())],
        );
        self.sign_out(reason).await
    }

    /// `throwFor()`: an unsuccessful response, with when it can be sent again.
    fn failure_for(&self, response: &Response) -> Error {
        let status = response.status().as_u16();
        let server_error = response.server_error();
        let error = response
            .json::<Value>()
            .ok()
            .and_then(|body| body.get("error").cloned())
            .unwrap_or(Value::Null);
        match self.provider {
            WatchHistoryProvider::Trakt => {
                let retry_after = if status == 429 {
                    // `(int) ($header ?: 10)`
                    let header = response.header("Retry-After").unwrap_or_default();
                    let seconds = if header.is_empty() || header == "0" {
                        10
                    } else {
                        crate::support::numbers::int(header.trim())
                    };
                    Some(seconds.max(1))
                } else if server_error {
                    Some(300)
                } else {
                    None
                };
                Failure::new(
                    lang::trans("Trakt returned HTTP :status.", &[("status", &status)]),
                    retry_after,
                )
                .into()
            }
            WatchHistoryProvider::Simkl => {
                let code = php::to_string(&error);
                let retry_after = if status == 400 && code == "RATE_LIMIT" {
                    Some(SIMKL_WRITE_LOCK_SECONDS)
                } else if status == 429 {
                    let header = response.header("Retry-After").unwrap_or_default();
                    let seconds = if header.is_empty() || header == "0" {
                        if code == "rate_limit" { 2 } else { 3600 }
                    } else {
                        crate::support::numbers::int(header.trim())
                    };
                    Some(seconds.max(1))
                } else if server_error {
                    Some(300)
                } else {
                    None
                };
                let suffix = if php::truthy(&error) {
                    format!(" ({code})")
                } else {
                    String::new()
                };
                Failure::new(
                    lang::trans(
                        "SIMKL returned HTTP :status:error.",
                        &[("status", &status), ("error", &suffix)],
                    ),
                    retry_after,
                )
                .into()
            }
            WatchHistoryProvider::Mdblist => {
                let retry_after = if status == 429 {
                    let header = header_int(response, "Retry-After");
                    let seconds = if header != 0 {
                        header
                    } else {
                        self.seconds_until_reset(response)
                    };
                    Some(seconds.max(1))
                } else if server_error {
                    Some(300)
                } else {
                    None
                };
                let suffix = match &error {
                    Value::String(code) => format!(" ({code})"),
                    _ => String::new(),
                };
                Failure::new(
                    lang::trans(
                        "MDBList returned HTTP :status:error.",
                        &[("status", &status), ("error", &suffix)],
                    ),
                    retry_after,
                )
                .into()
            }
        }
    }

    /// `secondsUntilReset()`: until the daily quota resets, capped at an hour.
    fn seconds_until_reset(&self, response: &Response) -> i64 {
        let reset = header_int(response, "X-RateLimit-Reset");
        if reset > 0 {
            (reset - app_time::instant().as_second()).clamp(1, 3600)
        } else {
            60
        }
    }

    /// `getJson()`: a JSON endpoint read as the account.
    async fn get_json(&mut self, path: &str, query: Vec<(String, String)>) -> Result<Value> {
        let response = self.authorized(false, path, Body::Query(query)).await?;
        if !response.successful() {
            return Err(self.failure_for(&response));
        }
        Ok(match response.json::<Value>() {
            Ok(data @ (Value::Array(_) | Value::Object(_))) => data,
            _ => Value::Array(Vec::new()),
        })
    }

    /// `scrobble()`: playback reported. `pause` saves resumable progress; `stop` at or past
    /// the watched threshold marks the title watched.
    pub async fn scrobble(&mut self, action: &str, item: &Item) -> Result<()> {
        let progress = json!(round2(item.progress.unwrap_or(0.0)));
        let mut body = Map::new();
        match self.provider {
            WatchHistoryProvider::Trakt => {
                body.extend(item.scrobble_payload());
                body.insert("progress".into(), progress);
            }
            WatchHistoryProvider::Simkl => {
                body.insert("progress".into(), progress);
                body.extend(item.scrobble_payload());
            }
            WatchHistoryProvider::Mdblist => {
                body.extend(mdblist_scrobble_media(item));
                body.insert("progress".into(), progress);
            }
        }
        let response = self
            .authorized(true, &format!("/scrobble/{action}"), Body::Json(Value::Object(body)))
            .await?;
        // 409: the title was scrobbled moments ago
        if response.successful() || response.status().as_u16() == 409 {
            return Ok(());
        }
        Err(self.failure_for(&response))
    }

    /// `fetchWatched()`: every movie and episode the account has watched.
    pub async fn fetch_watched(&mut self) -> Result<Vec<Item>> {
        let mut items = Vec::new();
        match self.provider {
            WatchHistoryProvider::Trakt => {
                let movies = self.get_json("/sync/watched/movies", Vec::new()).await?;
                for entry in entries(Some(&movies)) {
                    let movie = &entry["movie"];
                    items.extend(Item::from_remote(
                        false,
                        movie,
                        None,
                        None,
                        None,
                        entry.get("last_watched_at"),
                    ));
                }
                let shows = self.get_json("/sync/watched/shows", Vec::new()).await?;
                for entry in entries(Some(&shows)) {
                    let show = &entry["show"];
                    for season in entries(entry.get("seasons")) {
                        for episode in entries(season.get("episodes")) {
                            items.extend(Item::from_remote(
                                true,
                                show,
                                Some(int_or_zero(season.get("number"))),
                                Some(int_or_zero(episode.get("number"))),
                                None,
                                episode.get("last_watched_at"),
                            ));
                        }
                    }
                }
            }
            WatchHistoryProvider::Simkl => {
                let data = self
                    .get_json(
                        "/sync/all-items",
                        vec![
                            ("extended".into(), "full".into()),
                            ("episode_watched_at".into(), "yes".into()),
                        ],
                    )
                    .await?;
                for entry in entries(data.get("movies")) {
                    if entry.get("status").and_then(Value::as_str) != Some("completed") {
                        continue;
                    }
                    items.extend(Item::from_remote(
                        false,
                        &entry["movie"],
                        None,
                        None,
                        None,
                        entry.get("last_watched_at"),
                    ));
                }
                for bucket in ["shows", "anime"] {
                    for entry in entries(data.get(bucket)) {
                        let show = &entry["show"];
                        for season in entries(entry.get("seasons")) {
                            for episode in entries(season.get("episodes")) {
                                let watched_at = episode
                                    .get("watched_at")
                                    .filter(|at| !at.is_null())
                                    .or_else(|| entry.get("last_watched_at"));
                                items.extend(Item::from_remote(
                                    true,
                                    show,
                                    Some(int_or_zero(season.get("number"))),
                                    Some(int_or_zero(episode.get("number"))),
                                    None,
                                    watched_at,
                                ));
                            }
                        }
                    }
                }
            }
            WatchHistoryProvider::Mdblist => {
                // `WATCHED_PAGE_SIZE`: the most entries `/sync/watched` returns per page
                const PAGE_SIZE: i64 = 1000;
                let mut offset = 0;
                loop {
                    let data = self
                        .get_json(
                            "/sync/watched",
                            vec![
                                ("limit".into(), PAGE_SIZE.to_string()),
                                ("offset".into(), offset.to_string()),
                            ],
                        )
                        .await?;
                    for entry in entries(data.get("movies")) {
                        items.extend(Item::from_remote(
                            false,
                            &entry["movie"],
                            None,
                            None,
                            None,
                            entry.get("last_watched_at"),
                        ));
                    }
                    // `shows` and `seasons` are per-show summaries; `episodes` holds each
                    // watched episode with its show
                    for entry in entries(data.get("episodes")) {
                        let episode = &entry["episode"];
                        items.extend(Item::from_remote(
                            true,
                            &episode["show"],
                            Some(int_or_zero(episode.get("season"))),
                            Some(int_or_zero(episode.get("number"))),
                            None,
                            entry.get("last_watched_at"),
                        ));
                    }
                    offset += PAGE_SIZE;
                    if !data["pagination"].get("has_more").is_some_and(php::truthy) {
                        break;
                    }
                }
            }
        }
        Ok(items)
    }

    /// `fetchPlayback()`: movies and episodes stopped part-way, `progress` as a percentage.
    /// Every service answers `/sync/playback` in the same shape (SIMKL may put an anime's
    /// show under `anime`).
    pub async fn fetch_playback(&mut self) -> Result<Vec<Item>> {
        let data = self.get_json("/sync/playback", Vec::new()).await?;
        let mut items = Vec::new();
        for entry in entries(Some(&data)) {
            if !entry.is_object() && !entry.is_array() {
                continue;
            }
            let is_episode = entry.get("type").and_then(Value::as_str) == Some("episode");
            let media = if is_episode {
                entry
                    .get("show")
                    .filter(|show| !show.is_null())
                    .or_else(|| entry.get("anime"))
                    .cloned()
                    .unwrap_or(Value::Null)
            } else {
                entry.get("movie").cloned().unwrap_or(Value::Null)
            };
            let episode = &entry["episode"];
            items.extend(Item::from_remote(
                is_episode,
                &media,
                is_episode.then(|| int_or_zero(episode.get("season"))),
                is_episode.then(|| int_or_zero(episode.get("number"))),
                Some(entry.get("progress").filter(|p| !p.is_null()).map_or(0.0, php::float)),
                entry.get("paused_at"),
            ));
        }
        Ok(items)
    }

    /// `addToHistory()`: titles marked watched at their `watched_at`. How many movies and
    /// episodes the service recognised.
    pub async fn add_to_history(&mut self, items: &[Item]) -> Result<i64> {
        if items.is_empty() {
            return Ok(0);
        }
        let (path, added_key) = match self.provider {
            WatchHistoryProvider::Mdblist => ("/sync/watched", "updated"),
            _ => ("/sync/history", "added"),
        };
        let payload = history_payload(items, app_time::instant());
        let response = self.authorized(true, path, Body::Json(payload)).await?;
        if !response.successful() {
            return Err(self.failure_for(&response));
        }
        let data: Value = response.json().unwrap_or(Value::Null);
        let added = &data[added_key];
        Ok(int_or_zero(added.get("movies")) + int_or_zero(added.get("episodes")))
    }

    /// `startDeviceAuth()`: a code the user enters at the service's link. Pass its
    /// `device_code` and `code_verifier` back to `poll_device_auth` until it's approved.
    pub async fn start_device_auth(&self) -> Result<DeviceAuth> {
        let client_id = self.client_id();
        let (pkce, path, body, fallback_url, fallback_expiry) = match self.provider {
            WatchHistoryProvider::Trakt => {
                let (verifier, challenge) = pkce_pair();
                (
                    verifier,
                    "/oauth/device/code",
                    Body::Json(json!({
                        "client_id": client_id,
                        "code_challenge": challenge,
                        "code_challenge_method": "S256",
                    })),
                    "https://trakt.tv/activate",
                    600,
                )
            }
            WatchHistoryProvider::Simkl => {
                let (verifier, challenge) = pkce_pair();
                (
                    verifier,
                    "/oauth2/device",
                    Body::Form(vec![
                        ("client_id", client_id),
                        ("scope", "media:read media:write".to_owned()),
                        ("code_challenge", challenge),
                        ("code_challenge_method", "S256".to_owned()),
                    ]),
                    "https://simkl.com/pin",
                    900,
                )
            }
            WatchHistoryProvider::Mdblist => {
                if client_id.is_empty() {
                    return Err(Failure::new(
                        lang::get(
                            "No MDBList client id is configured. Set MDBLIST_CLIENT_ID to the client id of an MDBList \"Device Code App\".",
                        ),
                        None,
                    )
                    .into());
                }
                // The device flow doesn't use PKCE
                (
                    String::new(),
                    "/oauth/device-authorization/",
                    Body::Form(vec![("client_id", client_id), ("scope", "write".to_owned())]),
                    "https://mdblist.com/oauth/device/",
                    300,
                )
            }
        };
        let response = self.send(true, path, None, &body).await?;
        if !response.successful() {
            return Err(Failure::new(
                lang::trans(
                    &format!("{} did not start the sign-in (HTTP :status).", self.label()),
                    &[("status", &response.status().as_u16())],
                ),
                None,
            )
            .into());
        }
        let data: Value = response.json().unwrap_or(Value::Null);
        let text = |key: &str| data.get(key).map(php::to_string).unwrap_or_default();
        // `$response->json('a') ?: $response->json('b') ?: 'fallback'`
        let first_truthy = |keys: &[&str], fallback: &str| {
            keys.iter()
                .filter_map(|key| data.get(*key))
                .find(|value| php::truthy(value))
                .map_or_else(|| fallback.to_owned(), php::to_string)
        };
        let verification_url = match self.provider {
            WatchHistoryProvider::Trakt => first_truthy(&["verification_url"], fallback_url),
            _ => first_truthy(&["verification_uri_complete", "verification_uri"], fallback_url),
        };
        let number = |key: &str, fallback: i64| {
            data.get(key)
                .filter(|value| php::truthy(value))
                .map_or(fallback, php::int)
        };
        Ok(DeviceAuth {
            device_code: text("device_code"),
            user_code: text("user_code"),
            verification_url,
            expires_in: number("expires_in", fallback_expiry),
            interval: number("interval", 5),
            code_verifier: pkce,
        })
    }

    /// `pollDeviceAuth()`: whether the user approved the code yet. On approval the tokens
    /// and the account name are saved.
    pub async fn poll_device_auth(&mut self, device_code: &str, code_verifier: &str) -> Result<DeviceAuthStatus> {
        let client_id = self.client_id();
        let device_grant = "urn:ietf:params:oauth:grant-type:device_code".to_owned();
        let (path, body) = match self.provider {
            WatchHistoryProvider::Trakt => (
                "/oauth/device/token",
                Body::Json(json!({
                    "code": device_code,
                    "client_id": client_id,
                    "code_verifier": code_verifier,
                })),
            ),
            WatchHistoryProvider::Simkl => (
                "/oauth2/token",
                Body::Form(vec![
                    ("grant_type", device_grant),
                    ("client_id", client_id),
                    ("device_code", device_code.to_owned()),
                    ("code_verifier", code_verifier.to_owned()),
                ]),
            ),
            WatchHistoryProvider::Mdblist => (
                "/oauth/token/",
                Body::Form(vec![
                    ("grant_type", device_grant),
                    ("client_id", client_id),
                    ("device_code", device_code.to_owned()),
                ]),
            ),
        };
        let response = self.send(true, path, None, &body).await?;
        if response.successful() {
            let data: Value = response.json().unwrap_or(Value::Null);
            self.save_tokens(&data).await?;
            self.save_account_name().await?;
            return Ok(DeviceAuthStatus::Connected);
        }
        Ok(match self.provider {
            WatchHistoryProvider::Trakt => match response.status().as_u16() {
                400 => DeviceAuthStatus::Pending,
                429 => DeviceAuthStatus::SlowDown,
                418 => DeviceAuthStatus::Denied,
                _ => DeviceAuthStatus::Expired,
            },
            _ => {
                let error = response
                    .json::<Value>()
                    .ok()
                    .and_then(|body| body.get("error").map(php::to_string))
                    .unwrap_or_default();
                match error.as_str() {
                    "authorization_pending" => DeviceAuthStatus::Pending,
                    "slow_down" => DeviceAuthStatus::SlowDown,
                    "access_denied" => DeviceAuthStatus::Denied,
                    _ => DeviceAuthStatus::Expired,
                }
            }
        })
    }

    /// `revoke()`: the tokens invalidated at the service. Best effort: the local copy is
    /// cleared either way, so a failure is ignored.
    pub async fn revoke(&self) {
        let token = match self.provider {
            WatchHistoryProvider::Simkl => self
                .refresh_token()
                .ok()
                .flatten()
                .or_else(|| self.access_token().ok().flatten()),
            _ => self.access_token().ok().flatten(),
        };
        let Some(token) = token.filter(|token| !token.is_empty()) else {
            return;
        };
        let client_id = self.client_id();
        let (path, body) = match self.provider {
            WatchHistoryProvider::Trakt => (
                "/oauth/revoke",
                Body::Json(json!({ "token": token, "client_id": client_id })),
            ),
            WatchHistoryProvider::Simkl => (
                "/oauth2/revoke",
                Body::Form(vec![("client_id", client_id), ("token", token)]),
            ),
            WatchHistoryProvider::Mdblist => {
                if client_id.is_empty() {
                    return;
                }
                (
                    "/oauth/revoke_token/",
                    Body::Form(vec![("client_id", client_id), ("token", token)]),
                )
            }
        };
        let _ = self.send(true, path, None, &body).await;
    }

    /// `fetchAccountName()`: the signed-in account's name, `None` when the service didn't say.
    async fn fetch_account_name(&mut self) -> Result<Option<String>> {
        let path = match self.provider {
            WatchHistoryProvider::Mdblist => "/user",
            _ => "/users/settings",
        };
        let response = self.authorized(false, path, Body::Query(Vec::new())).await?;
        if !response.successful() {
            return Ok(None);
        }
        let data: Value = response.json().unwrap_or(Value::Null);
        let keys: &[&str] = match self.provider {
            WatchHistoryProvider::Trakt => &["/user/username", "/user/name"],
            WatchHistoryProvider::Simkl => &["/user/name"],
            WatchHistoryProvider::Mdblist => &["/username", "/name"],
        };
        Ok(keys
            .iter()
            .filter_map(|key| data.pointer(key))
            .find(|value| php::truthy(value))
            .map(php::to_string))
    }

    /// `saveAccountName()`: best effort, after a sign-in.
    async fn save_account_name(&mut self) -> laravel::Result<()> {
        let name = match self.fetch_account_name().await {
            Ok(name) => name,
            Err(Error::Remote(_)) => return Ok(()),
            Err(Error::App(error)) => return Err(error),
        };
        if let Some(name) = name.filter(|name| !name.trim().is_empty()) {
            update!(WatchHistoryIntegration::query().filter(WatchHistoryIntegration::id.eq(self.integration.id)) {
                account_name: Some(name.clone()),
                updated_at: Some(self.now()),
            })
            .await?;
            self.integration.account_name = Some(name);
        }
        Ok(())
    }

    /// `testConnection()`: the saved sign-in still works (reading the account, which also
    /// refreshes an expiring token). The account name, saved.
    pub async fn test_connection(&mut self) -> Result<String> {
        let name = self.fetch_account_name().await?.filter(|name| !name.trim().is_empty());
        let Some(name) = name else {
            return Err(Failure::new(
                lang::trans(
                    ":provider did not return the account. Try again later.",
                    &[("provider", &self.label())],
                ),
                None,
            )
            .into());
        };
        update!(WatchHistoryIntegration::query().filter(WatchHistoryIntegration::id.eq(self.integration.id)) {
            account_name: Some(name.clone()),
            last_error: None,
            updated_at: Some(self.now()),
        })
        .await?;
        self.integration.account_name = Some(name.clone());
        self.integration.last_error = None;
        Ok(name)
    }

    /// `WatchHistoryIntegration::disconnect()`: signed out, keeping the row and its
    /// Playlist Auths for a reconnect.
    pub async fn disconnect(&mut self) -> laravel::Result<()> {
        update!(WatchHistoryIntegration::query().filter(WatchHistoryIntegration::id.eq(self.integration.id)) {
            access_token: None,
            refresh_token: None,
            token_expires_at: None,
            account_name: None,
            last_error: None,
            updated_at: Some(self.now()),
        })
        .await?;
        self.integration.access_token = None;
        self.integration.refresh_token = None;
        self.integration.token_expires_at = None;
        self.integration.account_name = None;
        self.integration.last_error = None;
        Ok(())
    }
}

/// A started device sign-in (`startDeviceAuth()`'s array).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DeviceAuth {
    pub device_code: String,
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: i64,
    pub interval: i64,
    pub code_verifier: String,
}

/// `pollDeviceAuth()`'s answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceAuthStatus {
    Connected,
    Pending,
    SlowDown,
    Expired,
    Denied,
}

/// `pkcePair()`: a 64 character verifier and its S256 challenge (unpadded base64url).
fn pkce_pair() -> (String, String) {
    let verifier = laravel::str::random(64);
    (verifier.clone(), pkce_challenge(&verifier))
}

fn pkce_challenge(verifier: &str) -> String {
    use sha2::{Digest, Sha256};
    crate::support::hash::base64_encode(&Sha256::digest(verifier.as_bytes()))
        .replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_owned()
}

/// `round($value, 2)`.
fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// `MdblistClient::scrobbleMedia()`: the season and episode nested inside the `show`.
fn mdblist_scrobble_media(item: &Item) -> Map<String, Value> {
    let mut payload = item.scrobble_payload();
    if !item.is_episode {
        return payload;
    }
    let mut show = match payload.remove("show") {
        Some(Value::Object(show)) => show,
        _ => Map::new(),
    };
    show.insert(
        "season".into(),
        json!({"number": item.season, "episode": {"number": item.episode}}),
    );
    let mut media = Map::new();
    media.insert("show".into(), Value::Object(show));
    media
}

/// A show in a history body: its `json_encode`d ids (the grouping key), the ids, and its
/// seasons' episodes.
type HistoryShow = (String, Map<String, Value>, Vec<(i64, Vec<Value>)>);

/// `historyPayload()`: the `{movies, shows}` body the history endpoints take, episodes grouped
/// by show and season in the order they came.
fn history_payload(items: &[Item], now: Timestamp) -> Value {
    let mut movies = Vec::new();
    let mut shows: Vec<HistoryShow> = Vec::new();
    for item in items {
        let watched_at = zulu(item.watched_at.unwrap_or(now));
        if !item.is_episode {
            movies.push(json!({"ids": item.ids, "watched_at": watched_at}));
            continue;
        }
        let key = php::json_encode(&item.ids);
        let index = match shows.iter().position(|(existing, ..)| *existing == key) {
            Some(index) => index,
            None => {
                shows.push((key, item.ids.clone(), Vec::new()));
                shows.len() - 1
            }
        };
        let seasons = &mut shows[index].2;
        let season = item.season.unwrap_or_default();
        let position = match seasons.iter().position(|(number, _)| *number == season) {
            Some(position) => position,
            None => {
                seasons.push((season, Vec::new()));
                seasons.len() - 1
            }
        };
        seasons[position]
            .1
            .push(json!({"number": item.episode, "watched_at": watched_at}));
    }
    let shows: Vec<Value> = shows
        .into_iter()
        .map(|(_, ids, seasons)| {
            json!({
                "ids": ids,
                "seasons": seasons
                    .into_iter()
                    .map(|(number, episodes)| json!({"number": number, "episodes": episodes}))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({"movies": movies, "shows": shows})
}

/// `WatchHistoryScrobbler::parseClientProviders()`: the `client_scrobblers` request value, a
/// comma separated string (how M3U TV sends form fields) or a list of provider names.
pub fn parse_client_providers(value: Option<&Value>) -> Vec<String> {
    let values: Vec<String> = match value {
        Some(Value::Array(items)) => items.iter().map(php::to_string).collect(),
        Some(Value::Object(map)) => map.values().map(php::to_string).collect(),
        Some(other) => php::to_string(other).split(',').map(str::to_owned).collect(),
        None => vec![String::new()],
    };
    values
        .into_iter()
        .map(|provider| provider.trim().to_lowercase())
        // `array_filter()` drops "" and "0"
        .filter(|provider| !provider.is_empty() && provider != "0")
        .collect()
}

/// `WatchHistoryScrobbler::itemFor()`: how the services identify the movie or episode a
/// progress row is for, or `None` when the library has no external id for it.
pub async fn item_for(progress: &ViewerWatchProgress, timezone: &TimeZone) -> laravel::Result<Option<Item>> {
    let percent = match progress.duration_seconds.filter(|duration| *duration > 0) {
        Some(duration) => Some((f64::from(progress.position_seconds) / f64::from(duration) * 100.0).min(100.0)),
        None => progress.completed.then_some(100.0),
    };
    let watched_at = Some(app_time::from_wall_clock(progress.last_watched_at, timezone));
    let Some(stream_id) = progress.stream_id else {
        return Ok(None);
    };

    match progress.content_type.as_str() {
        "vod" => {
            let Some(channel) = Channel::query()
                .filter(Channel::id.eq(stream_id) & Channel::is_aio_failover_clone.eq(false))
                .first()
                .await?
            else {
                return Ok(None);
            };
            let tmdb = match progress.tmdb_id.filter(|id| *id != 0) {
                Some(id) => Some(json!(id)),
                None => channel.movie_tmdb_id().map(Value::from),
            };
            let ids = Item::normalize_ids(tmdb.as_ref(), channel.movie_imdb_id().as_ref(), None);
            if ids.is_empty() {
                return Ok(None);
            }
            let title = channel
                .title
                .clone()
                .filter(|title| php::truthy(&json!(title)))
                .or_else(|| channel.name.clone());
            let year = channel
                .year
                .as_deref()
                .map(crate::support::numbers::int)
                .filter(|year| *year != 0);
            Ok(Some(Item {
                is_episode: false,
                ids,
                title,
                year,
                season: None,
                episode: None,
                progress: percent,
                watched_at,
            }))
        }
        "episode" => {
            let Some(episode) = Episode::query()
                .filter(Episode::id.eq(stream_id) & Episode::is_aio_failover_clone.eq(false))
                .first()
                .await?
            else {
                return Ok(None);
            };
            let series = match episode.series_id {
                Some(id) => Series::query().filter(Series::id.eq(id)).first().await?,
                None => None,
            };
            let Some(series) = series else {
                return Ok(None);
            };
            let (tmdb, tvdb, imdb) = series.movie_db_ids();
            let ids = Item::normalize_ids(tmdb.map(Value::from).as_ref(), imdb.as_ref(), tvdb.as_ref());
            let season = progress.season_number.map(i64::from).or(episode.season.map(i64::from));
            let number = progress
                .episode_number
                .map(i64::from)
                .or(episode.episode_num.map(i64::from))
                .filter(|number| *number != 0);
            let (Some(season), Some(number)) = (season, number) else {
                return Ok(None);
            };
            if ids.is_empty() {
                return Ok(None);
            }
            Ok(Some(Item {
                is_episode: true,
                ids,
                title: series.name.clone(),
                year: None,
                season: Some(season),
                episode: Some(number),
                progress: percent,
                watched_at,
            }))
        }
        _ => Ok(None),
    }
}

/// `WatchHistoryScrobbler::push()`: what changed since the last push sent. The action sent
/// (`stop`, `pause`) or why nothing was (`unidentified`, `unchanged`).
pub async fn push(client: &mut Client, progress: &ViewerWatchProgress, timezone: &TimeZone) -> Result<&'static str> {
    let Some(item) = item_for(progress, timezone).await? else {
        return Ok("unidentified");
    };
    let integration_id = client.integration().id;
    let state = WatchHistorySyncState::query()
        .filter(
            WatchHistorySyncState::watch_history_integration_id.eq(integration_id)
                & WatchHistorySyncState::viewer_watch_progress_id.eq(progress.id),
        )
        .first()
        .await?;

    let (action, percent) = if progress.completed {
        if state.as_ref().is_some_and(|state| state.completed) {
            return Ok("unchanged");
        }
        let percent = item.progress.unwrap_or(100.0).max(90.0);
        client.scrobble("stop", &item.with_progress(percent)).await?;
        ("stop", percent)
    } else {
        let Some(percent) = item.progress.filter(|percent| *percent >= 1.0) else {
            return Ok("unchanged");
        };
        if let Some(state) = &state
            && !state.completed
            && (state.progress.to_f64().unwrap_or_default() - percent).abs() < MIN_PROGRESS_CHANGE
        {
            return Ok("unchanged");
        }
        client.scrobble("pause", &item).await?;
        ("pause", percent)
    };

    save_sync_state(integration_id, progress.id, progress.completed, percent, timezone).await?;
    let now = app_time::now(timezone);
    update!(WatchHistoryIntegration::query().filter(WatchHistoryIntegration::id.eq(integration_id)) {
        last_pushed_at: Some(now),
        last_error: None,
        updated_at: Some(now),
    })
    .await?;
    Ok(action)
}

/// `WatchHistorySyncState::updateOrCreate()`: what the account now holds for the row.
pub async fn save_sync_state(
    integration_id: i64,
    progress_id: i64,
    completed: bool,
    percent: f64,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let now = Some(app_time::now(timezone));
    let progress: Decimal = format!("{:.2}", round2(percent)).parse().unwrap_or_default();
    let existing = WatchHistorySyncState::query()
        .filter(
            WatchHistorySyncState::watch_history_integration_id.eq(integration_id)
                & WatchHistorySyncState::viewer_watch_progress_id.eq(progress_id),
        )
        .first()
        .await?;
    match existing {
        Some(state) => {
            update!(WatchHistorySyncState::query().filter(WatchHistorySyncState::id.eq(state.id)) {
                completed,
                progress,
                pushed_at: now,
                updated_at: now,
            })
            .await?;
        }
        None => {
            create!(WatchHistorySyncState {
                watch_history_integration_id: integration_id,
                viewer_watch_progress_id: progress_id,
                completed,
                progress,
                pushed_at: now,
                created_at: now,
                updated_at: now,
            })
            .await?;
        }
    }
    Ok(())
}

/// `WatchHistorySyncService::run()`'s counts, for the notification.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncStats {
    pub imported: i64,
    pub updated: i64,
    pub unchanged: i64,
    pub unmatched: i64,
    pub exported: i64,
    pub cleared: i64,
}

/// `HISTORY_BATCH_SIZE`: titles per history write.
const HISTORY_BATCH_SIZE: usize = 250;

/// `LOOKUP_CHUNK_SIZE`: ids per library lookup query.
const LOOKUP_CHUNK_SIZE: usize = 1000;

/// The modes `run()` takes (`WatchHistorySyncService::MODES`).
pub const SYNC_MODES: [&str; 4] = ["import", "replace", "export", "sync"];

/// A viewer and the playlist it watches.
struct SyncViewer {
    viewer: crate::models::PlaylistViewer,
    playlist: crate::playlist::output::Playlist,
}

/// What a remote title matched in a viewer's library.
#[derive(Clone)]
enum LibraryEntry {
    Movie(Box<Channel>),
    Episode(Box<Episode>),
}

impl LibraryEntry {
    fn id(&self) -> i64 {
        match self {
            Self::Movie(channel) => channel.id,
            Self::Episode(episode) => episode.id,
        }
    }

    /// `durationOf()`: `info.duration_secs`, when positive.
    fn duration(&self) -> Option<i32> {
        let info = match self {
            Self::Movie(channel) => &channel.info,
            Self::Episode(episode) => &episode.info,
        };
        let seconds = int_or_zero(info.as_ref().and_then(|info| info.get("duration_secs")));
        (seconds > 0).then(|| i32::try_from(seconds).unwrap_or(i32::MAX))
    }
}

#[derive(Default)]
struct Library {
    movies: std::collections::HashMap<String, LibraryEntry>,
    episodes: std::collections::HashMap<String, LibraryEntry>,
}

impl Library {
    /// `findInLibrary()`.
    fn find(&self, item: &Item) -> Option<&LibraryEntry> {
        let bucket = if item.is_episode { &self.episodes } else { &self.movies };
        item.match_keys().iter().find_map(|key| bucket.get(key))
    }
}

/// `WatchHistorySyncService`: an on-demand bulk sync between a Playlist Auth's watch progress
/// and an account. Only titles the library has an external id for are matched; the rest are
/// counted as unmatched and left alone.
///
/// - import: the account's watched titles and resume points copied in, keeping local
///   progress that's newer.
/// - replace: the auth's movie and episode progress cleared first, then an import.
/// - export: local watched titles marked watched on the account (titles it already has are
///   skipped, so plays aren't duplicated).
/// - sync: an import, then an export.
pub async fn sync(client: &mut Client, playlist_auth: &crate::models::PlaylistAuth, mode: &str) -> Result<SyncStats> {
    let timezone = client.timezone.clone();
    let viewers = sync_viewers(playlist_auth, &timezone).await?;
    let viewer_ids: Vec<i64> = viewers.iter().map(|viewer| viewer.viewer.id).collect();
    let mut stats = SyncStats::default();
    let mut remote_watched = None;

    if matches!(mode, "import" | "replace" | "sync") {
        let watched = client.fetch_watched().await?;
        let playback = client.fetch_playback().await?;

        if mode == "replace" {
            let cleared = ViewerWatchProgress::query()
                .filter(
                    ViewerWatchProgress::playlist_viewer_id.is_in(viewer_ids.clone())
                        & ViewerWatchProgress::content_type.is_in(vec!["vod", "episode"]),
                )
                .delete()
                .await?;
            stats.cleared = i64::try_from(cleared).unwrap_or(i64::MAX);
        }

        for viewer in &viewers {
            import_into(
                viewer,
                client.integration().id,
                &watched,
                &playback,
                &mut stats,
                &timezone,
            )
            .await?;
        }
        remote_watched = Some(watched);
    }

    if matches!(mode, "export" | "sync") {
        let watched = match remote_watched {
            Some(watched) => watched,
            None => client.fetch_watched().await?,
        };
        stats.exported = export(client, &viewer_ids, &watched).await?;
    }

    let now = app_time::now(&timezone);
    update!(WatchHistoryIntegration::query().filter(WatchHistoryIntegration::id.eq(client.integration().id)) {
        last_synced_at: Some(now),
        last_error: None,
        updated_at: Some(now),
    })
    .await?;
    Ok(stats)
}

/// `viewersFor()`: every viewer signed in with the auth. Before any device has used it, the
/// viewer for its assigned playlist is made (as the Xtream API does on first use) so there's
/// somewhere to import into.
async fn sync_viewers(
    playlist_auth: &crate::models::PlaylistAuth,
    timezone: &TimeZone,
) -> laravel::Result<Vec<SyncViewer>> {
    use crate::models::PlaylistViewer;
    use crate::playlist::output::{self, Kind};

    let mut viewers = PlaylistViewer::query()
        .filter(PlaylistViewer::playlist_auth_id.eq(playlist_auth.id))
        .order_by(PlaylistViewer::id)
        .get()
        .await?;
    if viewers.is_empty()
        && let Some(playlist) = crate::xtream::login::assigned_playlist(playlist_auth.id).await?
    {
        let now = Some(app_time::now(timezone));
        viewers.push(
            create!(PlaylistViewer {
                ulid: laravel::str::ulid().to_string(),
                name: playlist_auth.name.clone().unwrap_or_default(),
                is_admin: false,
                playlist_auth_id: Some(playlist_auth.id),
                viewerable_type: playlist.kind.morph(),
                viewerable_id: playlist.id,
                created_at: now,
                updated_at: now,
            })
            .await?,
        );
    }

    let mut resolved = Vec::new();
    for viewer in viewers {
        let Some(kind) = Kind::from_morph(&viewer.viewerable_type) else {
            continue;
        };
        if let Some(playlist) = output::find(kind, viewer.viewerable_id).await? {
            resolved.push(SyncViewer { viewer, playlist });
        }
    }
    Ok(resolved)
}

/// `importInto()`.
async fn import_into(
    viewer: &SyncViewer,
    integration_id: i64,
    watched: &[Item],
    playback: &[Item],
    stats: &mut SyncStats,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let library = library_lookup(&viewer.playlist, watched.iter().chain(playback)).await?;
    for item in watched {
        import_item(viewer, integration_id, item, &library, true, stats, timezone).await?;
    }
    for item in playback {
        import_item(viewer, integration_id, item, &library, false, stats, timezone).await?;
    }
    Ok(())
}

/// `importItem()`.
async fn import_item(
    viewer: &SyncViewer,
    integration_id: i64,
    item: &Item,
    library: &Library,
    is_watched: bool,
    stats: &mut SyncStats,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let Some(content) = library.find(item) else {
        stats.unmatched += 1;
        return Ok(());
    };
    let content_type = if item.is_episode { "episode" } else { "vod" };
    let remote_at = item.watched_at.unwrap_or_else(app_time::instant);

    let existing = ViewerWatchProgress::query()
        .filter(
            ViewerWatchProgress::playlist_viewer_id.eq(viewer.viewer.id)
                & ViewerWatchProgress::content_type.eq(content_type)
                & ViewerWatchProgress::stream_id.eq(content.id()),
        )
        .first()
        .await?;

    // Local progress that's newer than the account's wins
    if let Some(existing) = &existing
        && app_time::from_wall_clock(existing.last_watched_at, timezone) >= remote_at
    {
        stats.unchanged += 1;
        return Ok(());
    }
    if is_watched && existing.as_ref().is_some_and(|existing| existing.completed) {
        stats.unchanged += 1;
        return Ok(());
    }

    let duration = existing
        .as_ref()
        .and_then(|existing| existing.duration_seconds)
        .filter(|duration| *duration != 0)
        .or_else(|| content.duration());
    if !is_watched && duration.is_none() {
        // A resume point can't be placed without knowing the runtime
        stats.unmatched += 1;
        return Ok(());
    }
    let position = if is_watched {
        duration
            .or_else(|| existing.as_ref().map(|existing| existing.position_seconds))
            .unwrap_or(0)
    } else {
        (item.progress.unwrap_or(0.0) / 100.0 * f64::from(duration.unwrap_or_default())).round() as i32
    };
    let tmdb_id = existing
        .as_ref()
        .and_then(|existing| existing.tmdb_id)
        .or_else(|| match content {
            LibraryEntry::Movie(channel) => channel.movie_tmdb_id(),
            LibraryEntry::Episode(episode) => episode.tmdb_id.map(i64::from),
        });
    let (series_id, season_number, episode_number) = match content {
        LibraryEntry::Episode(episode) => (
            episode.series_id,
            episode.season.and_then(|season| i16::try_from(season).ok()),
            episode.episode_num.and_then(|number| i16::try_from(number).ok()),
        ),
        LibraryEntry::Movie(_) => (None, None, None),
    };
    let last_watched_at = app_time::wall_clock(remote_at, timezone);
    let now = Some(app_time::now(timezone));

    let progress_id = match &existing {
        Some(existing) => {
            let query = ViewerWatchProgress::query().filter(ViewerWatchProgress::id.eq(existing.id));
            if item.is_episode {
                update!(query {
                    completed: is_watched,
                    position_seconds: position,
                    duration_seconds: duration,
                    last_watched_at,
                    tmdb_id,
                    series_id,
                    season_number,
                    episode_number,
                    updated_at: now,
                })
                .await?;
            } else {
                update!(query {
                    completed: is_watched,
                    position_seconds: position,
                    duration_seconds: duration,
                    last_watched_at,
                    tmdb_id,
                    updated_at: now,
                })
                .await?;
            }
            stats.updated += 1;
            existing.id
        }
        None => {
            let created = create!(ViewerWatchProgress {
                playlist_viewer_id: viewer.viewer.id,
                content_type: content_type.to_owned(),
                stream_id: Some(content.id()),
                completed: is_watched,
                // The column's default
                watch_count: 1,
                position_seconds: position,
                duration_seconds: duration,
                last_watched_at,
                tmdb_id,
                series_id,
                season_number,
                episode_number,
                created_at: now,
                updated_at: now,
            })
            .await?;
            stats.imported += 1;
            created.id
        }
    };

    // Recorded as already on the account so a later save doesn't send it back
    let percent = if is_watched {
        100.0
    } else {
        item.progress.unwrap_or(0.0)
    };
    save_sync_state(integration_id, progress_id, is_watched, percent, timezone).await
}

/// `export()`: the viewers' watched titles the account doesn't have yet, added to its history.
async fn export(client: &mut Client, viewer_ids: &[i64], remote_watched: &[Item]) -> Result<i64> {
    use futures_util::TryStreamExt;

    let mut on_account: std::collections::HashSet<String> = remote_watched.iter().flat_map(Item::match_keys).collect();
    let mut pending: Vec<(i64, Item)> = Vec::new();
    let mut exported = 0;
    let timezone = client.timezone.clone();

    let query = ViewerWatchProgress::query()
        .filter(
            ViewerWatchProgress::playlist_viewer_id.is_in(viewer_ids.to_vec())
                & ViewerWatchProgress::content_type.is_in(vec!["vod", "episode"])
                & ViewerWatchProgress::completed.eq(true),
        )
        .order_by(ViewerWatchProgress::id);
    let mut pages = query.chunk(LOOKUP_CHUNK_SIZE as u64);
    while let Some(page) = pages.try_next().await? {
        for row in page {
            let Some(item) = item_for(&row, &timezone).await? else {
                continue;
            };
            let keys = item.match_keys();
            if keys.iter().any(|key| on_account.contains(key)) {
                continue;
            }
            on_account.extend(keys);
            pending.push((row.id, item));
            if pending.len() >= HISTORY_BATCH_SIZE {
                exported += send_history_batch(client, &std::mem::take(&mut pending)).await?;
            }
        }
    }
    if !pending.is_empty() {
        exported += send_history_batch(client, &pending).await?;
    }
    Ok(exported)
}

/// `sendHistoryBatch()`: one history write, waited out and tried again once when the service
/// asks for two minutes or less.
async fn send_history_batch(client: &mut Client, items: &[(i64, Item)]) -> Result<i64> {
    let titles: Vec<Item> = items.iter().map(|(_, item)| item.clone()).collect();
    let added = match client.add_to_history(&titles).await {
        Err(Error::Remote(failure)) if failure.retry_after.is_some_and(|seconds| seconds <= 120) => {
            let seconds = failure.retry_after.unwrap_or_default();
            laravel::task::sleep(std::time::Duration::from_secs(seconds.max(0) as u64)).await;
            client.add_to_history(&titles).await?
        }
        result => result?,
    };

    let timezone = client.timezone.clone();
    for (progress_id, _) in items {
        save_sync_state(client.integration().id, *progress_id, true, 100.0, &timezone).await?;
    }

    // SIMKL holds a 20 second write lock after each history write
    if client.provider() == WatchHistoryProvider::Simkl {
        laravel::task::sleep(std::time::Duration::from_secs(SIMKL_WRITE_LOCK_SECONDS as u64)).await;
    }
    Ok(added)
}

/// `libraryLookup()`: the playlist's library entries the remote titles could refer to, keyed
/// by every external id they carry.
async fn library_lookup<'a>(
    playlist: &crate::playlist::output::Playlist,
    items: impl Iterator<Item = &'a Item>,
) -> laravel::Result<Library> {
    use std::collections::BTreeSet;

    let mut movie_ids: [(&str, BTreeSet<String>); 2] = [("tmdb", BTreeSet::new()), ("imdb", BTreeSet::new())];
    let mut show_ids: [(&str, BTreeSet<String>); 3] = [
        ("tmdb", BTreeSet::new()),
        ("imdb", BTreeSet::new()),
        ("tvdb", BTreeSet::new()),
    ];
    for item in items {
        for (source, id) in &item.ids {
            let bucket = if item.is_episode {
                show_ids.iter_mut().find(|(name, _)| name == source)
            } else {
                movie_ids.iter_mut().find(|(name, _)| name == source)
            };
            if let Some((_, ids)) = bucket {
                ids.insert(php::to_string(id));
            }
        }
    }

    // A standard playlist's own entries; the other kinds look across the owner's
    let standard = playlist.kind == crate::playlist::output::Kind::Standard;
    let mut library = Library::default();

    for (source, ids) in &movie_ids {
        let ids: Vec<String> = ids.iter().cloned().collect();
        for chunk in ids.chunks(LOOKUP_CHUNK_SIZE) {
            let column = if *source == "tmdb" {
                Channel::tmdb_id
            } else {
                Channel::imdb_id
            };
            let mut filter = Channel::user_id.eq(playlist.user_id)
                & Channel::is_vod.eq(true)
                & Channel::is_aio_failover_clone.eq(false)
                & column.is_in(chunk.to_vec());
            if standard {
                filter &= Channel::playlist_id.eq(playlist.id);
            }
            for channel in Channel::query().filter(filter).get().await? {
                let id = if *source == "tmdb" {
                    &channel.tmdb_id
                } else {
                    &channel.imdb_id
                };
                let key = format!("movie:{source}:{}", id.clone().unwrap_or_default());
                library
                    .movies
                    .entry(key)
                    .or_insert_with(|| LibraryEntry::Movie(Box::new(channel)));
            }
        }
    }

    // Series ids by series, in the order PHP collects them
    let mut series_keys: Vec<(i64, Vec<String>)> = Vec::new();
    for (source, ids) in &show_ids {
        let ids: Vec<String> = ids.iter().cloned().collect();
        for chunk in ids.chunks(LOOKUP_CHUNK_SIZE) {
            let column = match *source {
                "tmdb" => Series::tmdb_id,
                "imdb" => Series::imdb_id,
                _ => Series::tvdb_id,
            };
            let mut filter = Series::user_id.eq(playlist.user_id) & column.is_in(chunk.to_vec());
            if standard {
                filter &= Series::playlist_id.eq(playlist.id);
            }
            for show in Series::query().filter(filter).get().await? {
                let id = match *source {
                    "tmdb" => &show.tmdb_id,
                    "imdb" => &show.imdb_id,
                    _ => &show.tvdb_id,
                };
                // The editor casts `tmdb_id` and `tvdb_id` to integers
                let id = id.clone().unwrap_or_default();
                let id = if *source == "imdb" {
                    id
                } else {
                    crate::support::numbers::int(&id).to_string()
                };
                let key = format!("{source}:{id}");
                match series_keys.iter_mut().find(|(series_id, _)| *series_id == show.id) {
                    Some((_, keys)) => keys.push(key),
                    None => series_keys.push((show.id, vec![key])),
                }
            }
        }
    }

    let series_ids: Vec<i64> = series_keys.iter().map(|(id, _)| *id).collect();
    for chunk in series_ids.chunks(LOOKUP_CHUNK_SIZE) {
        for episode in Episode::query()
            .filter(Episode::series_id.is_in(chunk.to_vec()) & Episode::is_aio_failover_clone.eq(false))
            .get()
            .await?
        {
            let Some((_, keys)) = series_keys
                .iter()
                .find(|(series_id, _)| Some(*series_id) == episode.series_id)
            else {
                continue;
            };
            let season = episode.season.map(|season| season.to_string()).unwrap_or_default();
            let number = episode.episode_num.map(|number| number.to_string()).unwrap_or_default();
            for show_key in keys {
                library
                    .episodes
                    .entry(format!("episode:{show_key}:{season}:{number}"))
                    .or_insert_with(|| LibraryEntry::Episode(Box::new(episode.clone())));
            }
        }
    }
    Ok(library)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenges_are_unpadded_base64url_sha256() {
        // RFC 7636, appendix B
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let (verifier, challenge) = pkce_pair();
        assert_eq!(verifier.len(), 64);
        assert_eq!(challenge, pkce_challenge(&verifier));
    }
}
