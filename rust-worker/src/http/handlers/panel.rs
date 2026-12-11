//! The panel API (`routes/panel.php`): the Filament panel's actions, which the editor runs
//! here with a signed POST to `/internal/panel/{path}` (`App\Services\RustPanel`) straight to
//! this server, never through nginx. Each answers with data (the panel builds its own
//! notifications), or the errors the PHP action (`App\Panel\...`) would throw.
//!
//! An action is a handler `async fn(&Call<'_>) -> laravel::Result<Response>` listed in
//! `actions!` below, beside the PHP action with the same `PATH`. It reads its input as a
//! `#[laravel::input]` struct carrying the PHP action's rules (`call.input()`), loads its
//! records through their policy (`call.authorized()`), and returns errors with `?`: input the
//! rules refuse goes back to the editor, whose validator words the errors; a refusal or a
//! missing record is rendered as Laravel renders it.

use std::collections::HashSet;

use hmac::{Hmac, KeyInit, Mac};
use laravel::auth::Ability;
use laravel::db::Builder;
use laravel::model::{Column, ComparableTo, Model};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::validation::{Field, InputValue, RuleError, ValidatesRequest, ValidationError, ValidationRule};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::Sha256;

use crate::http::response::{editor, php_json};
use crate::models::{Keyed, OutputUser, Playlist, PlaylistPolicy};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, callbacks};

mod bouquets;
mod cache;
mod categories;
mod channel_scrubbers;
mod channels;
mod custom_playlists;
mod dvr_recordings;
mod epg_maps;
mod epgs;
mod episodes;
mod groups;
mod media_servers;
mod merged;
mod merges;
mod networks;
mod playlists;
mod series;
mod stream_profiles;
mod tmdb;
mod tv_devices;
mod viewers;
mod vod;

/// The panel's actions: each path under `/internal/panel/` (the PHP action's `PATH`) and its
/// handler.
macro_rules! actions {
    ($($path:literal => $handler:path,)*) => {
        /// Every action's path, for the test that matches them to the PHP actions.
        #[cfg(test)]
        const PATHS: &[&str] = &[$($path),*];

        pub(super) fn routes(router: &mut Router) {
            $(
                router.post(concat!("/internal/panel/", $path), |request: Request| async move {
                    let call = match Call::verify(&request).await? {
                        Ok(call) => call,
                        Err(response) => return Ok(response),
                    };
                    call.answer($handler(&call).await)
                });
            )*
        }
    };
}

actions! {
    "bouquets/add-groups" => bouquets::add_groups,
    "bouquets/clean-up" => bouquets::clean_up,
    "cache/now" => cache::now,
    "cache/queue" => cache::queue,
    "categories/update" => categories::update,
    "categories/find-replace" => categories::find_replace,
    "categories/find-replace-reset" => categories::find_replace_reset,
    "channels/update" => channels::update,
    "channels/move" => channels::move_to_group,
    "channels/recount" => channels::recount,
    "channels/refresh-logo-cache" => channels::refresh_logo_cache,
    "channels/unmap-epg" => channels::unmap_epg,
    "channels/add-failovers" => channels::add_failovers,
    "channels/map-epg" => channels::map_epg,
    "channels/find-replace" => channels::find_replace,
    "channels/find-replace-reset" => channels::find_replace_reset,
    "channels/probe" => channels::probe,
    "custom-playlists/add-items" => custom_playlists::add_items,
    "custom-playlists/add-groups" => custom_playlists::add_groups,
    "custom-playlists/detach" => custom_playlists::detach,
    "custom-playlists/detach-items" => custom_playlists::detach_items,
    "custom-playlists/recount" => custom_playlists::recount,
    "custom-playlists/sort" => custom_playlists::sort,
    "custom-playlists/duplicate" => custom_playlists::duplicate,
    "epgs/process" => epgs::process,
    "epgs/cache" => epgs::cache,
    "epgs/reset" => epgs::reset,
    "epgs/retry-sd-login" => epgs::retry_sd_login,
    "epg-maps/run" => epg_maps::run,
    "epg-maps/candidates/apply" => epg_maps::apply,
    "epg-maps/candidates/change" => epg_maps::change,
    "epg-maps/candidates/skip" => epg_maps::skip,
    "epg-maps/candidates/build" => epg_maps::build,
    "epg-maps/candidates/reset" => epg_maps::reset,
    "media-servers/sync" => media_servers::sync,
    "media-servers/reset" => media_servers::reset,
    "media-servers/flush" => media_servers::flush,
    "networks/schedule" => networks::schedule,
    "channel-scrubbers/run" => channel_scrubbers::run,
    "channel-scrubbers/cancel" => channel_scrubbers::cancel,
    "dvr-recordings/retry" => dvr_recordings::retry,
    "dvr-recordings/cancel" => dvr_recordings::cancel,
    "dvr-recordings/comskip" => dvr_recordings::comskip,
    "dvr-recordings/nfo" => dvr_recordings::nfo,
    "tv-devices/logout" => tv_devices::logout,
    "tv-devices/revoke" => tv_devices::revoke,
    "tv-devices/restore" => tv_devices::restore,
    "stream-profiles/generate-defaults" => stream_profiles::generate_defaults,
    "playlist-viewers/clear-progress" => viewers::clear_progress,
    "watch-progress/mark" => viewers::mark,
    "episodes/update" => episodes::update,
    "episodes/probe" => episodes::probe,
    "groups/update" => groups::update,
    "groups/channels-enabled" => groups::channels_enabled,
    "groups/recount" => groups::recount,
    "groups/sort" => groups::sort,
    "groups/find-replace" => groups::find_replace,
    "groups/find-replace-reset" => groups::find_replace_reset,
    "merged/children" => merged::children,
    "merges/merge" => merges::merge,
    "merges/unmerge" => merges::unmerge,
    "playlists/reset" => playlists::reset,
    "playlists/reset-processing" => playlists::reset_processing,
    "playlists/process" => playlists::process,
    "playlists/process-series" => playlists::process_series,
    "playlists/process-vod" => playlists::process_vod,
    "playlists/duplicate" => playlists::duplicate,
    "playlists/copy-changes" => playlists::copy_changes,
    "playlists/migrate-provider" => playlists::migrate_provider,
    "playlists/purge-series" => playlists::purge_series,
    "playlists/unmap-epg" => playlists::unmap_epg,
    "series/move" => series::move_to_category,
    "series/update" => series::update,
    "series/refresh-logo-cache" => series::refresh_logo_cache,
    "series/process" => series::process,
    "series/sync-strm" => series::sync_strm,
    "series/find-replace" => series::find_replace,
    "series/probe" => series::probe,
    "series/import" => series::import,
    "tmdb/apply" => tmdb::apply,
    "tmdb/fetch" => tmdb::fetch,
    "tmdb/reclassify" => tmdb::reclassify,
    "vod/process" => vod::process,
    "vod/sync-strm" => vod::sync_strm,
    "vod/sort-release-date" => vod::sort_release_date,
}

/// `App\Services\RustPanel::SIGNATURE_LEEWAY`.
const SIGNATURE_LEEWAY: i64 = 300;

/// A verified panel request: who it runs as, and when.
struct Call<'a> {
    request: &'a Request,
    user: OutputUser,
    timezone: TimeZone,
    now: Timestamp,
}

/// Laravel's `boolean` rule, for a panel input's `bool` field: `true`, `false`, `1`, `0`, `"1"`
/// or `"0"`. A `bool` alone also takes form words such as `"yes"` and `"on"`, which the PHP
/// action refuses.
pub(super) struct Boolean;

impl ValidationRule for Boolean {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        match field.value {
            None | Some(InputValue::Bool(_)) => Ok(()),
            Some(InputValue::Number(number)) if matches!(number.as_i64(), Some(0 | 1)) => Ok(()),
            Some(InputValue::String(text)) if matches!(text.as_str(), "0" | "1") => Ok(()),
            Some(_) => Err(field.reject("The :attribute field must be true or false.")),
        }
    }
}

/// Laravel's `size` rule on an array: exactly this many entries. The framework's item counts
/// don't apply to a field decoded as a `nested` struct, so this counts the submitted object.
pub(super) struct Size(pub usize);

impl ValidationRule for Size {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        let entries = match field.value {
            None => return Ok(()),
            Some(InputValue::Object(object)) => object.len(),
            Some(InputValue::Array(list)) => list.len(),
            Some(_) => usize::MAX,
        };
        if entries == self.0 {
            Ok(())
        } else {
            Err(RuleError::invalid(format!(
                "The {} field must contain {} items.",
                field.name, self.0
            )))
        }
    }
}

/// Laravel's `numeric` rule (PHP's `is_numeric()`): a number, or text that is one, with optional
/// surrounding whitespace, a sign, a fraction and an exponent.
pub(super) struct Numeric;

impl ValidationRule for Numeric {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        match field.value {
            None | Some(InputValue::Number(_)) => Ok(()),
            Some(InputValue::String(text)) if is_numeric(text) => Ok(()),
            Some(_) => Err(field.reject("The :attribute field must be a number.")),
        }
    }
}

/// Laravel's `array` rule: a JSON object or list (a PHP array), or nothing.
pub(super) struct PhpArray;

impl ValidationRule for PhpArray {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        match field.value {
            None | Some(InputValue::Null | InputValue::Object(_) | InputValue::Array(_)) => Ok(()),
            Some(_) => Err(field.reject("The :attribute field must be an array.")),
        }
    }
}

/// PHP 8's `is_numeric()` on a string.
fn is_numeric(text: &str) -> bool {
    let text = text.trim_matches([' ', '\t', '\n', '\r', '\x0B', '\x0C']);
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(at) => (&unsigned[..at], Some(&unsigned[at + 1..])),
        None => (unsigned, None),
    };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let mantissa_ok = match mantissa.split_once('.') {
        Some((whole, fraction)) => {
            (digits(whole) || whole.is_empty())
                && (digits(fraction) || fraction.is_empty())
                && !(whole.is_empty() && fraction.is_empty())
        }
        None => digits(mantissa),
    };
    let exponent_ok = exponent.is_none_or(|exponent| digits(exponent.strip_prefix(['+', '-']).unwrap_or(exponent)));
    mantissa_ok && exponent_ok
}

/// Input the PHP action's validator is to answer: the request goes back to the editor.
#[derive(Debug)]
struct HandBack;

impl std::fmt::Display for HandBack {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("The editor validates this input.")
    }
}

impl std::error::Error for HandBack {}

/// `EpgCacheService::clearPlaylistEpgCacheFile()`: the playlist's cached EPG files (`table` is
/// its `getTable()`), whichever exist.
async fn clear_playlist_epg_cache(table: &str, id: i64) -> laravel::Result<()> {
    crate::playlist::output::epg::bulk_delete_cache_files(&[(table, &[id])]).await
}

/// The error that sends the request back to the editor.
fn hand_back() -> laravel::Error {
    laravel::Error::new(422, HandBack)
}

impl<'a> Call<'a> {
    /// `VerifyPanelSignature`: the call, or the response refusing it.
    async fn verify(request: &'a Request) -> laravel::Result<Result<Self, Response>> {
        let refused = || Ok(Err(message(401, "Invalid panel signature.")));
        let Some(user_id) = verified_user(request) else {
            return refused();
        };
        let Some(user) = OutputUser::query().find(user_id).await? else {
            return refused();
        };
        Ok(Ok(Self {
            request,
            user,
            timezone: GeneralSettings::load().await?.timezone(),
            now: app_time::instant(),
        }))
    }

    /// The handler's result as the response: a hand-back to the editor, and the refusals and
    /// missing records of `abort()` and `Gate::authorize()` as Laravel renders them.
    fn answer(&self, result: laravel::Result<Response>) -> laravel::Result<Response> {
        match result {
            Err(error) if error.is::<HandBack>() => Ok(editor(self.request)),
            Err(error) if matches!(error.status().as_u16(), 403 | 404) => {
                Ok(refusal(error.status().as_u16(), &error.to_string()))
            }
            result => result,
        }
    }

    /// The request's JSON body, validated by `T`'s rules (the PHP action's). Input they refuse
    /// goes back to the editor, so the errors are its validator's.
    async fn input<T: DeserializeOwned + ValidatesRequest + Send>(&self) -> laravel::Result<T> {
        match self.request.validate::<T>().await {
            Ok(input) => Ok(input),
            Err(ValidationError::Invalid(_)) => Err(hand_back()),
            Err(ValidationError::Failed(error)) => Err(error),
        }
    }

    /// The records `ids` names, in its order, once the user may each `ability`
    /// (`whereKey($ids)->get()`, then `Gate::authorize()` on each): a missing one is a 404
    /// saying `missing`, a refused one a 403.
    async fn authorized<M, A, X>(
        &self,
        query: Builder<M>,
        ids: &[i64],
        ability: A,
        missing: &str,
    ) -> laravel::Result<Vec<M>>
    where
        M: Model<Key = i64> + Keyed + Sync,
        A: for<'r> Ability<OutputUser, &'r M, X>,
    {
        let mut found = query.find_many(ids.iter().copied()).await?;
        let mut records = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(at) = found.iter().position(|record| record.key() == *id) else {
                return Err(laravel::abort_with(404, missing));
            };
            let record = found.swap_remove(at);
            self.user.authorize(ability, &record).await?;
            records.push(record);
        }
        Ok(records)
    }

    /// Checks the user owns each of the records `ids` names (or is an admin), as the model's
    /// owner policy decides, as a set in chunks (`PanelAction::owned()`), for selections too
    /// large to load: a missing one is a 404 saying `missing`, a refused one a 403, the first
    /// in `ids` order deciding.
    async fn owned<M, O>(
        &self,
        query: Builder<M>,
        key: Column<M, i64>,
        owner: Column<M, O>,
        ids: &[i64],
        missing: &str,
    ) -> laravel::Result<()>
    where
        M: Model<Key = i64> + Sync,
        i64: ComparableTo<O>,
    {
        let mut found = HashSet::with_capacity(ids.len());
        let mut foreign = HashSet::new();
        for chunk in ids.chunks(1000) {
            let chunk = query.clone().filter(key.is_in(chunk.iter().copied()));
            found.extend(chunk.pluck(key).await?);
            if !self.user.is_admin_or(None) {
                foreign.extend(chunk.filter(owner.is_distinct_from(self.user.id)).pluck(key).await?);
            }
        }
        for id in ids {
            if !found.contains(id) {
                return Err(laravel::abort_with(404, missing));
            }
            if foreign.contains(id) {
                return Err(laravel::abort_with(403, "This action is unauthorized."));
            }
        }
        Ok(())
    }

    /// `owned()`, then the records `ids` names, in its order (`findOrFail()` on each).
    async fn owned_records<M, O>(
        &self,
        query: Builder<M>,
        key: Column<M, i64>,
        owner: Column<M, O>,
        ids: &[i64],
        missing: &str,
    ) -> laravel::Result<Vec<M>>
    where
        M: Model<Key = i64> + Keyed + Sync,
        i64: ComparableTo<O>,
    {
        self.owned(query.clone(), key, owner, ids, missing).await?;
        let mut found = query.find_many(ids.iter().copied()).await?;
        let mut records = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(at) = found.iter().position(|record| record.key() == *id) else {
                return Err(laravel::abort_with(404, missing));
            };
            records.push(found.swap_remove(at));
        }
        Ok(records)
    }

    /// The records `ids` names, in its order, for an admin-only resource
    /// (`PanelAction::administered()`): anyone but an admin is refused (403), and a missing
    /// record is a 404 saying `missing`.
    async fn administered<M>(&self, query: Builder<M>, ids: &[i64], missing: &str) -> laravel::Result<Vec<M>>
    where
        M: Model<Key = i64> + Keyed + Sync,
    {
        if !self.user.is_admin_or(None) {
            return Err(laravel::abort_with(403, "This action is unauthorized."));
        }
        let mut found = query.find_many(ids.iter().copied()).await?;
        let mut records = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(at) = found.iter().position(|record| record.key() == *id) else {
                return Err(laravel::abort_with(404, missing));
            };
            records.push(found.swap_remove(at));
        }
        Ok(records)
    }

    /// A bulk action's scope, checked (`PanelAction::scope()`): the selected records (`ids`), one
    /// playlist's (`playlist_id`), or all the user's (`all_playlists`).
    async fn scope<M, O>(
        &self,
        query: Builder<M>,
        key: Column<M, i64>,
        owner: Column<M, O>,
        scope: (Option<&[i64]>, bool, Option<i64>),
        missing: &str,
    ) -> laravel::Result<()>
    where
        M: Model<Key = i64> + Sync,
        i64: ComparableTo<O>,
    {
        match scope {
            (Some(ids), _, _) => self.owned(query, key, owner, ids, missing).await,
            (None, true, _) => Ok(()),
            (None, false, None) => Err(hand_back()),
            (None, false, Some(playlist)) => {
                self.authorized(
                    Playlist::query(),
                    &[playlist],
                    PlaylistPolicy::update,
                    "Playlist not found.",
                )
                .await?;
                Ok(())
            }
        }
    }

    /// A queued action's work, once its input and records are checked: the editor runs the PHP
    /// action's `queue()` with this request's input (`QueuedPanelAction`).
    async fn queue(&self) -> laravel::Result<Response> {
        let input: serde_json::Value =
            serde_json::from_slice(self.request.content().map(|body| body.as_ref()).unwrap_or_default())
                .map_err(|_| hand_back())?;
        let path = self.request.uri().path().trim_start_matches("/internal/panel/");
        request_job(
            "panel_action",
            serde_json::json!({ "path": path, "user_id": self.user.id, "input": input }),
        )
        .await?;
        Ok(php_json(200, &serde_json::json!({ "queued": true })))
    }

    /// `freshTimestamp()` as a `timestamp(0)` column stores it.
    fn fresh_timestamp(&self) -> Timestamp {
        app_time::to_second(app_time::wall_clock(self.now, &self.timezone))
    }
}

/// `$model->update([...])`: only the columns whose value changes are written, and
/// `updated_at` is touched only when one does (Eloquent's dirty check). An uncast float
/// column compares as PHP's float text, so only 0 is unchanged.
#[derive(Default)]
struct Changes {
    values: laravel::db::Values,
    dirty: bool,
}

impl Changes {
    fn status(self, current: &str, status: &str) -> Self {
        self.set_if(current != status, "status", status.to_owned())
    }

    fn zero(self, column: &'static str, current: f64) -> Self {
        self.set_if(current != 0.0, column, 0.0)
    }

    fn set_if(mut self, changed: bool, column: &str, value: impl laravel::db::IntoExpr) -> Self {
        if changed {
            self.values = self.values.set(column, value);
            self.dirty = true;
        }
        self
    }

    /// Writes the changes, if any, to the record `query` selects.
    async fn save<M: Model>(self, call: &Call<'_>, query: Builder<M>) -> laravel::Result<()> {
        if self.dirty {
            query
                .update_values(self.values.set("updated_at", call.fresh_timestamp()))
                .await?;
        }
        Ok(())
    }
}

/// Work the editor's jobs still do (`App\Jobs\RustWorker\PanelJobRequested`).
pub(crate) async fn request_job(job: &str, data: serde_json::Value) -> laravel::Result<()> {
    callbacks::push(
        "default",
        "App\\Jobs\\RustWorker\\PanelJobRequested@handle",
        serde_json::json!({ "job": job, "data": data }),
    )
    .await
}

#[derive(Serialize)]
struct Message<'a> {
    message: &'a str,
}

fn message(status: u16, message: &str) -> Response {
    php_json(status, &Message { message })
}

/// An `abort()` or failed `Gate::authorize()`, rendered as Laravel renders an HTTP exception.
fn refusal(status: u16, message: &str) -> Response {
    super::xtream::pretty_json(status, &serde_json::json!({ "message": message }))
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
    let body = request.content().map(|body| body.as_ref()).unwrap_or_default();
    signing_mac(timestamp, user, request.method().as_str(), &path, body)
        .verify_slice(&hex::decode(signature).ok()?)
        .ok()?;
    Some(user)
}

/// `RustPanel::signature()`'s HMAC: `{timestamp}\n{user}\n{method}\n{path}\n{body}` with the
/// app key. Both directions sign with it (the panel API and the editor's internal routes).
pub(crate) fn signing_mac(timestamp: &str, user: i64, method: &str, path: &str, body: &[u8]) -> Hmac<Sha256> {
    let key = laravel::config().app.key.clone().unwrap_or_default();
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key.as_bytes()).expect("HMAC takes any key length");
    mac.update(format!("{timestamp}\n{user}\n{method}\n{path}\n").as_bytes());
    mac.update(body);
    mac
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::PATHS;

    /// `answer()` renders a refusal's message as the error displays it.
    #[test]
    fn is_numeric_matches_php() {
        for numeric in ["1", "-2", "+1.5", ".5", "5.", "1e3", "1.5E-2", " 3", "3 ", "\t-0.25\n"] {
            assert!(super::is_numeric(numeric), "{numeric:?}");
        }
        for text in [
            "", " ", ".", "-", "1e", "e3", "1.2.3", "0x1A", "1_000", "yes", "1 2", "--1",
        ] {
            assert!(!super::is_numeric(text), "{text:?}");
        }
    }

    #[test]
    fn an_abort_displays_its_message() {
        assert_eq!(
            laravel::abort_with(404, "Playlist not found.").to_string(),
            "Playlist not found."
        );
    }

    /// Every PHP action (`app/Panel`, `public const PATH = '...'`) has its Rust route, and
    /// every route its PHP action.
    #[test]
    fn serves_every_php_action() {
        fn php_paths(dir: &std::path::Path, paths: &mut BTreeSet<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    php_paths(&path, paths);
                } else if let Ok(source) = std::fs::read_to_string(&path)
                    && let Some(rest) = source.split("public const PATH = '").nth(1)
                {
                    paths.insert(rest.split('\'').next().unwrap().to_owned());
                }
            }
        }
        let mut php = BTreeSet::new();
        php_paths(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../app/Panel"),
            &mut php,
        );
        let rust: BTreeSet<String> = PATHS.iter().map(|path| (*path).to_owned()).collect();
        assert_eq!(rust, php);
    }
}
