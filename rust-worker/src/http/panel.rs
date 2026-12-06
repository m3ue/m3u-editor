//! The panel API (`routes/panel.php`): the Filament panel's actions, which the editor runs
//! here with a signed POST to `/internal/panel/{path}` (`App\Services\RustPanel`) straight to
//! this server, never through nginx. Each answers with data (the panel builds its own
//! notifications), or the errors the PHP action (`App\Panel\...`) would throw. Input the PHP
//! validator would refuse goes back to the editor, which runs the PHP action instead.

use hmac::{Hmac, KeyInit, Mac};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::Sha256;

use super::response::{editor, php_json};
use crate::models::OutputUser;
use crate::support::app_time;
use crate::support::settings::GeneralSettings;

mod playlists;

pub(super) fn routes(router: &mut Router) {
    router.post("/internal/panel/playlists/reset", |request: Request| {
        handle(request, Action::ResetPlaylists)
    });
    router.post("/internal/panel/playlists/reset-processing", |request: Request| {
        handle(request, Action::ResetPlaylistProcessing)
    });
    router.post("/internal/panel/playlists/process", |request: Request| {
        handle(request, Action::ProcessPlaylists)
    });
    router.post("/internal/panel/playlists/process-series", |request: Request| {
        handle(request, Action::ProcessPlaylistSeries)
    });
    router.post("/internal/panel/playlists/process-vod", |request: Request| {
        handle(request, Action::ProcessPlaylistVod)
    });
    router.post("/internal/panel/playlists/duplicate", |request: Request| {
        handle(request, Action::DuplicatePlaylists)
    });
}

#[derive(Debug, Clone, Copy)]
enum Action {
    ResetPlaylists,
    ResetPlaylistProcessing,
    ProcessPlaylists,
    ProcessPlaylistSeries,
    ProcessPlaylistVod,
    DuplicatePlaylists,
}

/// `App\Services\RustPanel::SIGNATURE_LEEWAY`.
const SIGNATURE_LEEWAY: i64 = 300;

/// A verified panel request: who it runs as, and its JSON body.
struct Call<'a> {
    request: &'a Request,
    user: PanelUser,
    input: Map<String, Value>,
    timezone: TimeZone,
    now: Timestamp,
}

impl Call<'_> {
    /// `freshTimestamp()` as a `timestamp(0)` column stores it.
    fn fresh_timestamp(&self) -> Timestamp {
        app_time::to_second(app_time::wall_clock(self.now, &self.timezone))
    }
}

/// The acting user, as the policies read them.
struct PanelUser {
    id: i64,
    is_admin: bool,
}

impl PanelUser {
    /// The `update` policies of the user's own records: an admin, or the owner.
    fn may_update(&self, owner: Option<i64>) -> bool {
        self.is_admin || owner == Some(self.id)
    }
}

#[derive(Serialize)]
struct Message {
    message: &'static str,
}

fn message(status: u16, message: &'static str) -> Response {
    php_json(status, &Message { message })
}

/// An `abort()` or failed `Gate::authorize()`, rendered as Laravel renders an HTTP exception.
fn refusal(status: u16, message: &'static str) -> Response {
    super::xtream::pretty_json(status, &serde_json::json!({ "message": message }))
}

/// `VerifyPanelSignature`, then the action.
async fn handle(request: Request, action: Action) -> laravel::Result<Response> {
    let Some(user_id) = verified_user(&request) else {
        return Ok(message(401, "Invalid panel signature."));
    };
    let Some(user) = OutputUser::query().find(user_id).await? else {
        return Ok(message(401, "Invalid panel signature."));
    };
    // `$request->json()->all()`: anything but a JSON object is the PHP validator's to refuse
    let Ok(Value::Object(input)) =
        serde_json::from_slice::<Value>(request.content().map(|body| body.as_ref()).unwrap_or_default())
    else {
        return Ok(editor(&request));
    };
    let timezone = GeneralSettings::load().await?.timezone();
    let call = Call {
        request: &request,
        user: PanelUser {
            id: user.id,
            is_admin: user.is_admin.unwrap_or(false),
        },
        input,
        timezone,
        now: app_time::instant(),
    };
    match action {
        Action::ResetPlaylists => playlists::reset(&call).await,
        Action::ResetPlaylistProcessing => playlists::reset_processing(&call).await,
        Action::ProcessPlaylists => playlists::process(&call).await,
        Action::ProcessPlaylistSeries => playlists::process_series(&call).await,
        Action::ProcessPlaylistVod => playlists::process_vod(&call).await,
        Action::DuplicatePlaylists => playlists::duplicate(&call).await,
    }
}

/// The user a request's signature names: its timestamp within the leeway of the real clock,
/// and the HMAC of `{timestamp}\n{user}\n{method}\n{path}\n{body}` with the app key matching.
fn verified_user(request: &Request) -> Option<i64> {
    let header = |name: &str| request.header(name).unwrap_or_default();
    let (user, timestamp, signature) = (
        header("x-panel-user"),
        header("x-panel-timestamp"),
        header("x-panel-signature"),
    );
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(user) || !digits(timestamp) {
        return None;
    }
    let sent_at: i64 = timestamp.parse().ok()?;
    if (Timestamp::now().as_second() - sent_at).abs() > SIGNATURE_LEEWAY {
        return None;
    }
    let user: i64 = user.parse().ok()?;
    // `'/'.$request->path()`: the path without its outer slashes
    let path = format!("/{}", request.uri().path().trim_matches('/'));
    let key = laravel::config().app.key.clone().unwrap_or_default();
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key.as_bytes()).expect("HMAC takes any key length");
    mac.update(format!("{timestamp}\n{user}\n{}\n{path}\n", request.method()).as_bytes());
    mac.update(request.content().map(|body| body.as_ref()).unwrap_or_default());
    mac.verify_slice(&hex::decode(signature).ok()?).ok()?;
    Some(user)
}

/// `$input[$key]` as a non-empty list of distinct integers (`['required', 'array', 'min:1']`
/// with `['required', 'integer', 'distinct']` items), or `None` for anything the validator
/// might refuse or read differently (numeric strings, say).
fn distinct_ids(input: &Map<String, Value>, key: &str) -> Option<Vec<i64>> {
    let Some(Value::Array(items)) = input.get(key) else {
        return None;
    };
    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        let id = item.as_i64()?;
        if ids.contains(&id) {
            return None;
        }
        ids.push(id);
    }
    (!ids.is_empty()).then_some(ids)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::distinct_ids;

    #[test]
    fn reads_only_what_the_validator_passes() {
        let ids = |value| distinct_ids(json!({ "ids": value }).as_object().unwrap(), "ids");
        assert_eq!(ids(json!([3, 1])), Some(vec![3, 1]));
        for refused in [
            json!([]),
            json!(["1"]),
            json!([1, 1]),
            json!([1.5]),
            json!(null),
            json!({"a": 1}),
        ] {
            assert_eq!(ids(refused.clone()), None, "{refused}");
        }
    }
}
