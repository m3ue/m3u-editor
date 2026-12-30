//! `RunPostProcess`: a post process (an email, a webhook or a local script) run for a playlist
//! or EPG event, its conditions checked against the playlist or EPG, a log row and a
//! notification left behind.

use std::net::SocketAddr;
use std::time::Duration;

use laravel::db::{self, col};
use laravel::http::client::{self, reqwest};
use laravel::model::create;
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::mail::PostProcessMail;
use crate::models::{Epg, OutputUser, Playlist, PostProcess, PostProcessLog};
use crate::notifications::Notification;
use crate::playlist::output;
use crate::support::json::{self as php_json, Array, Key};
use crate::support::settings::GeneralSettings;
use crate::support::url::{console_root, rawurlencode, urlencode};
use crate::support::{app_time, network_guard, strings};

/// `$maxLogs`: the logs a post process keeps.
const MAX_LOGS: u64 = 50;

/// Guzzle's `allow_redirects` default.
const MAX_REDIRECTS: usize = 5;

/// What a post process runs for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Playlist,
    Epg,
}

/// The playlist or EPG a post process runs for, by id, or by its attributes when its row is
/// already gone (a `deleted` event).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Target {
    #[serde(rename = "type")]
    pub kind: Kind,
    pub id: i64,
    #[serde(default)]
    pub attributes: Option<Attributes>,
}

/// The playlist or EPG columns a post process reads.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Attributes {
    pub id: i64,
    pub uuid: String,
    pub name: String,
    pub url: Option<String>,
    pub status: String,
    pub sync_time: Option<f64>,
    pub user_id: Option<i64>,
}

/// The playlist or EPG, with what its sync changed.
struct Subject {
    kind: Kind,
    attributes: Attributes,
    /// `sync_stats.time` of the sync the post process follows.
    stats_time: Option<Value>,
    /// The counts and `•`-joined names of what the sync added and removed.
    changes: Map<String, Value>,
}

/// Queue a run of each enabled post process of `target` for `event` (the editor's listeners
/// and `FireStreamFilesSyncedEvent`). `sync_status_id` is a playlist sync's
/// `playlist_sync_statuses` row.
pub async fn dispatch(target: Target, event: &str, sync_status_id: Option<i64>) -> laravel::Result<()> {
    // A playlist's morph alias, or its class name for assignments saved before the alias
    let morphs: &[&str] = match target.kind {
        Kind::Playlist => &["playlist", "App\\Models\\Playlist"],
        Kind::Epg => &["App\\Models\\Epg"],
    };
    let ids: Vec<i64> = db::table("processables")
        .join(
            "post_processes",
            col("post_processes.id").eq(col("processables.post_process_id")),
        )
        .filter(
            col("processables.processable_type").is_in(morphs.to_vec())
                & col("processables.processable_id").eq(target.id)
                & col("post_processes.event").eq(event)
                & col("post_processes.enabled").eq(true),
        )
        .order_by(col("processables.id").asc())
        .pluck("post_processes.id")
        .await?;
    for post_process_id in ids {
        crate::jobs::RunPostProcess {
            post_process_id,
            target: target.clone(),
            sync_status_id,
        }
        .dispatch()
        .await?;
    }
    Ok(())
}

/// `RunPostProcess::handle()`. Nothing happens when the post process or its playlist or EPG
/// is gone.
pub async fn run(post_process_id: i64, target: &Target, sync_status_id: Option<i64>) -> laravel::Result<()> {
    let Some(post_process) = PostProcess::query().find(post_process_id).await? else {
        return Ok(());
    };
    let Some(subject) = subject(target, sync_status_id).await? else {
        return Ok(());
    };
    let metadata = &post_process.metadata;
    let send_failed = metadata.get("send_failed").is_some_and(php_json::truthy);
    if subject.attributes.status == "failed" && !send_failed {
        return Ok(());
    }

    let name = subject.attributes.name.clone();
    let user_id = subject.attributes.user_id;
    if !conditions_met(post_process.conditions.as_ref(), &subject) {
        log(
            &post_process,
            &name,
            "skipped",
            "Post process skipped: conditions not met",
        )
        .await?;
        return Ok(());
    }

    let result = execute(&post_process, &subject).await;
    match result {
        Ok(outcome) => {
            log(&post_process, &name, outcome.status, &outcome.body).await?;
            if let Some(user_id) = user_id {
                let notification = if outcome.status == "success" {
                    Notification::success()
                } else {
                    Notification::danger()
                };
                notification
                    .title(outcome.title)
                    .body(outcome.body)
                    .send_to(user_id)
                    .await?;
            }
        }
        Err(message) => {
            let error = format!("Error running post processing for \"{name}\": {message}");
            tracing::error!("{error}");
            log(&post_process, &name, "error", &error).await?;
            if let Some(user_id) = user_id {
                let title = format!("Error running post processing for \"{name}\"");
                Notification::danger()
                    .title(&title)
                    .body("Please view your notifications for details.")
                    .broadcast(user_id)
                    .await;
                Notification::danger()
                    .title(title)
                    .body(error)
                    .send_to_database(user_id)
                    .await?;
            }
        }
    }

    prune_logs(post_process.id).await
}

/// A finished run's log status and notification.
struct Outcome {
    status: &'static str,
    title: String,
    body: String,
}

impl Outcome {
    fn succeeded(name: &str, body: String) -> Self {
        Self {
            status: "success",
            title: format!("Post processing for \"{name}\" completed successfully"),
            body,
        }
    }

    fn failed(name: &str, body: String) -> Self {
        Self {
            status: "error",
            title: format!("Error running post processing for \"{name}\""),
            body,
        }
    }
}

/// The email, webhook or script, by what the path looks like. `Err` is the message of what
/// PHP's `catch` logs.
async fn execute(post_process: &PostProcess, subject: &Subject) -> Result<Outcome, String> {
    let metadata = &post_process.metadata;
    let path = metadata.get("path").map(php_json::to_string).unwrap_or_default();
    if path.contains('@') {
        send_email(metadata, &path, subject).await
    } else if path.starts_with("http") {
        call_webhook(metadata, &path, subject).await
    } else {
        run_script(post_process, metadata, &path, subject).await
    }
}

async fn send_email(metadata: &Value, path: &str, subject: &Subject) -> Result<Outcome, String> {
    let name = &subject.attributes.name;
    let mut variables: Vec<(String, String)> = Vec::new();
    for variable in list(metadata, "email_vars") {
        let key = variable.get("value").map(php_json::to_string).unwrap_or_default();
        let value = php_json::to_string(&variable_value(subject, &key).await.map_err(|error| error.to_string())?);
        match variables.iter_mut().find(|(existing, _)| *existing == key) {
            Some(entry) => entry.1 = value,
            None => variables.push((key, value)),
        }
    }
    let text = |key: &str, default: String| match metadata.get(key) {
        None | Some(Value::Null) => default,
        Some(value) => php_json::to_string(value),
    };
    let mail = PostProcessMail {
        subject: text("subject", format!("Sync completed for \"{name}\"")),
        body: text(
            "body",
            format!("Sync completed for \"{name}\". Please see below for details."),
        ),
        variables,
    };
    // `Mail::to(explode(',', $path))`: Symfony trims each address
    let recipients: Vec<String> = path.split(',').map(|address| address.trim().to_owned()).collect();
    laravel::mail::to(recipients)
        .send(mail)
        .await
        .map_err(|error| error.to_string())?;

    Ok(Outcome {
        status: "success",
        title: format!("Post processing email for \"{name}\""),
        body: "Email sent with details.".into(),
    })
}

async fn call_webhook(metadata: &Value, url: &str, subject: &Subject) -> Result<Outcome, String> {
    let guarded = !crate::config::editor().private_webhook_urls_allowed();
    if guarded && network_guard::assert_url_safe(url, &[]).await.is_err() {
        tracing::warn!(url, "RunPostProcess blocked SSRF attempt to private/reserved URL");
        return Err(format!(
            "Webhook URL '{url}' resolves to a private or reserved address and cannot be used."
        ));
    }

    let post = metadata.get("post").is_some_and(php_json::truthy);
    let json_body = metadata.get("json_body").is_some_and(php_json::truthy);
    let no_body = metadata.get("no_body").is_some_and(php_json::truthy);
    let mut variables: Array<Value> = Array::default();
    for variable in list(metadata, "post_vars") {
        let name = variable
            .get("variable_name")
            .map(php_json::to_string)
            .unwrap_or_default();
        let key = variable.get("value").map(php_json::to_string).unwrap_or_default();
        let value = variable_value(subject, &key).await.map_err(|error| error.to_string())?;
        variables.set(Key::from_php_string(&name), value);
    }

    let mut headers: Vec<(String, String)> = vec![("Accept".into(), "application/json".into())];
    for header in list(metadata, "headers") {
        let name = header.get("header_name").map(php_json::to_string).unwrap_or_default();
        let value = header.get("header_value").map(php_json::to_string).unwrap_or_default();
        set_header(&mut headers, name, value);
    }

    let request = if post && no_body {
        Request::post(url, Body::Raw(String::new(), "text/plain"))
    } else if post && json_body {
        set_header(&mut headers, "Content-Type".into(), "application/json".into());
        Request::post(url, Body::Raw(json_object(&variables), "application/json"))
    } else if post {
        Request::post(
            url,
            Body::Raw(build_query(&variables, urlencode), "application/x-www-form-urlencoded"),
        )
    } else {
        Request::get(url, &build_query(&variables, rawurlencode))
    };

    let response = send(request, &headers, guarded).await?;
    let status = response.status().as_u16();
    let body = response.text().into_owned();
    Ok(if response.successful() {
        let body = if body.is_empty() {
            format!("Request completed successfully (HTTP {status})")
        } else {
            body
        };
        Outcome::succeeded(&subject.attributes.name, body)
    } else {
        let body = if body.is_empty() {
            format!("Request failed (HTTP {status})")
        } else {
            body
        };
        Outcome::failed(&subject.attributes.name, body)
    })
}

/// `$headers[$name] = $value`: a name already set exactly is replaced.
fn set_header(headers: &mut Vec<(String, String)>, name: String, value: String) {
    match headers.iter_mut().find(|(existing, _)| *existing == name) {
        Some(header) => header.1 = value,
        None => headers.push((name, value)),
    }
}

/// The headers as Guzzle sends them: names differing only in case are one header with each
/// value, here joined on one line (as HTTP reads the lines Guzzle sends).
fn merged_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    let mut merged: Vec<(String, String)> = Vec::new();
    for (name, value) in headers {
        match merged
            .iter_mut()
            .find(|(existing, _)| existing.eq_ignore_ascii_case(name))
        {
            Some(header) => {
                header.1.push_str(", ");
                header.1.push_str(value);
            }
            None => merged.push((name.clone(), value.clone())),
        }
    }
    merged
}

#[derive(Clone)]
enum Body {
    None,
    Raw(String, &'static str),
}

#[derive(Clone)]
struct Request {
    method: reqwest::Method,
    url: String,
    body: Body,
}

impl Request {
    fn post(url: &str, body: Body) -> Self {
        Self {
            method: reqwest::Method::POST,
            url: url.to_owned(),
            body,
        }
    }

    /// `Http::get($url, $vars)`, the variables added to the URL's own query string.
    fn get(url: &str, query: &str) -> Self {
        let mut url = url.to_owned();
        if !query.is_empty() {
            let (base, fragment) = url
                .split_once('#')
                .map_or((url.as_str(), None), |(base, fragment)| (base, Some(fragment)));
            let separator = match base.find('?') {
                Some(at) if at + 1 < base.len() => "&",
                Some(_) => "",
                None => "?",
            };
            url = match fragment {
                Some(fragment) => format!("{base}{separator}{query}#{fragment}"),
                None => format!("{base}{separator}{query}"),
            };
        }
        Self {
            method: reqwest::Method::GET,
            url,
            body: Body::None,
        }
    }
}

/// The request and its redirects, as Guzzle follows them: at most five, a 301, 302 or 303
/// turning into a body-less GET. While private webhook URLs are blocked
/// (`PrivateNetworkGuard::connectGuardOptions()`), every hop's address is checked and the
/// connection pinned to it, so DNS rebinding can't reach a private address either.
async fn send(mut request: Request, headers: &[(String, String)], guarded: bool) -> Result<client::Response, String> {
    let mut headers = merged_headers(headers);
    let mut redirects = 0;
    loop {
        let parsed = reqwest::Url::parse(&request.url).map_err(|error| error.to_string())?;
        let pinned = if guarded {
            let ip = network_guard::assert_url_safe(&request.url, &[]).await?;
            let host = parsed
                .host_str()
                .unwrap_or_default()
                .trim_matches(['[', ']'])
                .to_owned();
            Some((host, SocketAddr::new(ip, parsed.port_or_known_default().unwrap_or(80))))
        } else {
            None
        };

        let mut pending = client::request(request.method.clone(), request.url.clone())
            .user_agent("GuzzleHttp/7")
            .timeout(30.seconds())
            .configure_transport(move |transport| {
                let transport = transport
                    .redirect(reqwest::redirect::Policy::none())
                    .connect_timeout(Duration::from_secs(10));
                match &pinned {
                    Some((host, address)) => transport.resolve(host, *address),
                    None => transport,
                }
            });
        for (name, value) in &headers {
            pending = pending.header(name, value);
        }
        if let Body::Raw(body, content_type) = &request.body {
            pending = pending.body(body.clone(), content_type);
        }
        let response = pending.await.map_err(|error| error.to_string())?;

        let location = response.header("Location").filter(|location| !location.is_empty());
        let (true, Some(location)) = (response.redirect(), location) else {
            return Ok(response);
        };
        if redirects == MAX_REDIRECTS {
            return Err(format!("Will not follow more than {MAX_REDIRECTS} redirects"));
        }
        redirects += 1;
        let next = parsed.join(location).map_err(|error| error.to_string())?;
        if !matches!(next.scheme(), "http" | "https") {
            return Err(format!(
                "Redirect URI, {next}, does not use one of the allowed redirect protocols: http, https"
            ));
        }
        if matches!(response.status().as_u16(), 301..=303) && request.method != reqwest::Method::GET {
            request.method = reqwest::Method::GET;
            request.body = Body::None;
        }
        // The credentials are for the webhook's own origin
        if !network_guard::same_origin(&request.url, next.as_str()) {
            headers.retain(|(name, _)| {
                !["authorization", "cookie"]
                    .iter()
                    .any(|credential| name.eq_ignore_ascii_case(credential))
            });
        }
        request.url = next.to_string();
    }
}

/// `http_build_query($variables)`: null values left out, floats as PHP prints them.
fn build_query(variables: &Array<Value>, encode: fn(&str) -> String) -> String {
    variables
        .iter()
        .filter(|(_, value)| !value.is_null())
        .map(|(key, value)| {
            let key = match key {
                Key::Int(key) => key.to_string(),
                Key::Str(key) => encode(key),
            };
            format!("{key}={}", encode(&php_json::to_string(value)))
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// `json_encode($variables)`: a list when the keys run 0..n, every non-ASCII character escaped.
fn json_object(variables: &Array<Value>) -> String {
    let is_list = variables
        .iter()
        .enumerate()
        .all(|(index, (key, _))| *key == Key::Int(index as i64));
    let items: Vec<String> = variables
        .iter()
        .map(|(key, value)| {
            let value = php_json::json_encode_ascii(value);
            if is_list {
                return value;
            }
            let key = match key {
                Key::Int(key) => key.to_string(),
                Key::Str(key) => key.clone(),
            };
            format!("{}:{value}", php_json::json_encode_ascii(&key))
        })
        .collect();
    if is_list {
        format!("[{}]", items.join(","))
    } else {
        format!("{{{}}}", items.join(","))
    }
}

async fn run_script(
    post_process: &PostProcess,
    metadata: &Value,
    path: &str,
    subject: &Subject,
) -> Result<Outcome, String> {
    // Scripts run as the worker's OS user, so only an admin may own one
    let owner = OutputUser::query()
        .find(post_process.user_id)
        .await
        .map_err(|error| error.to_string())?;
    if !owner.is_some_and(|owner| owner.is_admin.unwrap_or(false)) {
        return Err("Local scripts can only be run by post processes owned by an admin.".into());
    }
    if !std::path::Path::new(path).is_file() {
        return Err(format!("Local script '{path}' was not found."));
    }

    let mut exports: Vec<(String, String)> = Vec::new();
    for variable in list(metadata, "script_vars") {
        let name = variable.get("export_name").map(php_json::to_string).unwrap_or_default();
        let key = variable.get("value").map(php_json::to_string).unwrap_or_default();
        let value = php_json::to_string(&variable_value(subject, &key).await.map_err(|error| error.to_string())?);
        exports.retain(|(existing, _)| *existing != name);
        exports.push((name, value));
    }

    // The path is the program itself, never a shell command line
    let child = tokio::process::Command::new(path)
        .envs(exports)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = match laravel::task::timeout(Duration::from_secs(60), child).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => return Err(error.to_string()),
        Err(_) => return Err(format!("The process \"'{path}'\" exceeded the timeout of 60 seconds.")),
    };
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let has_errors = !strings::trim(&stderr).is_empty();

    // The exit status decides the outcome; scripts may write diagnostics to stderr and still
    // succeed
    let name = &subject.attributes.name;
    if output.status.success() {
        let body = if has_errors {
            format!("{}\n\n[stderr]\n{stderr}", rtrim(&stdout))
        } else {
            stdout
        };
        Ok(Outcome::succeeded(name, body))
    } else {
        let body = if has_errors {
            stderr
        } else {
            format!("Script exited with status {}.", exit_code(output.status))
        };
        Ok(Outcome::failed(name, body))
    }
}

/// Symfony's `getExitCode()`: 128 plus the signal for a killed process.
fn exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

/// PHP's `rtrim()`.
fn rtrim(value: &str) -> &str {
    value.trim_end_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
}

/// A metadata list (`$metadata['email_vars'] ?? []`), its non-array entries skipped.
fn list<'a>(metadata: &'a Value, key: &str) -> impl Iterator<Item = &'a Map<String, Value>> {
    metadata
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
}

/// `checkConditions()`: every condition must hold.
fn conditions_met(conditions: Option<&Value>, subject: &Subject) -> bool {
    let Some(conditions) = conditions.filter(|conditions| php_json::truthy(conditions)) else {
        return true;
    };
    match conditions {
        Value::Array(items) => items.iter().all(|condition| condition_holds(condition, subject)),
        Value::Object(items) => items.values().all(|condition| condition_holds(condition, subject)),
        _ => true,
    }
}

/// `evaluateCondition()`.
fn condition_holds(condition: &Value, subject: &Subject) -> bool {
    let text = |key: &str| condition.get(key).map(php_json::to_string).unwrap_or_default();
    let (field, operator) = (text("field"), text("operator"));
    if strings::falsy(&field) || strings::falsy(&operator) {
        return false;
    }
    let expected = condition.get("value").cloned().unwrap_or(Value::Null);
    let actual = field_value(subject, &field);

    let numbers = || {
        (php_json::is_numeric(&actual) && php_json::is_numeric(&expected))
            .then(|| (php_json::float(&actual), php_json::float(&expected)))
    };
    let strings = || match (&actual, &expected) {
        (Value::String(actual), Value::String(expected)) => Some((actual.as_str(), expected.as_str())),
        _ => None,
    };
    match operator.as_str() {
        "equals" => php_json::loose_eq(&actual, &expected),
        "not_equals" => !php_json::loose_eq(&actual, &expected),
        "greater_than" => numbers().is_some_and(|(actual, expected)| actual > expected),
        "less_than" => numbers().is_some_and(|(actual, expected)| actual < expected),
        "greater_than_or_equal" => numbers().is_some_and(|(actual, expected)| actual >= expected),
        "less_than_or_equal" => numbers().is_some_and(|(actual, expected)| actual <= expected),
        "contains" => strings().is_some_and(|(actual, expected)| actual.contains(expected)),
        "not_contains" => strings().is_some_and(|(actual, expected)| !actual.contains(expected)),
        "starts_with" => strings().is_some_and(|(actual, expected)| actual.starts_with(expected)),
        "ends_with" => strings().is_some_and(|(actual, expected)| actual.ends_with(expected)),
        "is_true" | "is_not_empty" => php_json::truthy(&actual),
        "is_false" | "is_empty" => !php_json::truthy(&actual),
        _ => false,
    }
}

/// `getFieldValue()`: what a condition compares, null when the playlist or EPG has none.
fn field_value(subject: &Subject, field: &str) -> Value {
    let attributes = &subject.attributes;
    match field {
        "id" => json!(attributes.id),
        "uuid" => json!(attributes.uuid),
        "name" => json!(attributes.name),
        "url" => json!(attributes.url),
        "status" => json!(attributes.status),
        "time" => subject.time(),
        _ => subject.changes.get(field).cloned().unwrap_or(Value::Null),
    }
}

/// `outputVariableValue()`: what an email, webhook or script variable sends. `url` is where
/// the playlist or EPG is shared (its M3U URL, login included, or its EPG file).
async fn variable_value(subject: &Subject, key: &str) -> laravel::Result<Value> {
    let attributes = &subject.attributes;
    Ok(match key {
        "url" => match subject.kind {
            Kind::Epg => json!(format!("{}/epgs/{}/epg.xml", console_root(), attributes.uuid)),
            Kind::Playlist => json!(playlist_url(attributes).await?),
        },
        "status" => json!(attributes.status),
        "time" => match subject.time() {
            Value::Null => json!(""),
            time => time,
        },
        "id" => json!(attributes.id),
        "uuid" => json!(attributes.uuid),
        "name" => json!(attributes.name),
        _ => subject.changes.get(key).cloned().unwrap_or_else(|| json!("")),
    })
}

/// `PlaylistFacade::getUrls($playlist)['m3u']`. A deleted playlist's is its plain route.
async fn playlist_url(attributes: &Attributes) -> laravel::Result<Option<String>> {
    let root = console_root();
    let Some(playlist) = output::find(output::Kind::Standard, attributes.id).await? else {
        return Ok(Some(format!("{root}/{}/playlist.m3u", attributes.uuid)));
    };
    let now = app_time::now(&GeneralSettings::load().await?.timezone());
    Ok(output::urls::urls(&playlist, &root, now)
        .await?
        .and_then(|urls| urls.m3u))
}

impl Subject {
    /// `$model->time ?? $model->sync_time`: the sync's own duration, else the stored one.
    fn time(&self) -> Value {
        match &self.stats_time {
            Some(time) if !time.is_null() => time.clone(),
            _ => self.attributes.sync_time.map_or(Value::Null, |time| json!(time)),
        }
    }
}

/// The playlist or EPG, and for a playlist sync what it changed (`addedGroups()` and the
/// rest, counted and named).
async fn subject(target: &Target, sync_status_id: Option<i64>) -> laravel::Result<Option<Subject>> {
    let attributes = match (&target.attributes, target.kind) {
        (Some(attributes), _) => attributes.clone(),
        (None, Kind::Playlist) => match Playlist::query().find(target.id).await? {
            Some(playlist) => Attributes {
                id: playlist.id,
                uuid: playlist.uuid,
                name: playlist.name,
                url: playlist.url,
                status: playlist.status,
                sync_time: playlist.sync_time,
                user_id: playlist.user_id,
            },
            None => return Ok(None),
        },
        (None, Kind::Epg) => match Epg::query().find(target.id).await? {
            Some(epg) => Attributes {
                id: epg.id,
                uuid: epg.uuid.to_string(),
                name: epg.name,
                url: epg.url,
                status: epg.status,
                sync_time: epg.sync_time,
                user_id: Some(epg.user_id),
            },
            None => return Ok(None),
        },
    };

    let mut stats_time = None;
    let mut changes = Map::new();
    if let Some(sync_status_id) = sync_status_id
        && let Some(status) = crate::models::PlaylistSyncStatus::query().find(sync_status_id).await?
    {
        stats_time = status.sync_stats.as_ref().and_then(|stats| stats.get("time")).cloned();
        let logs: Vec<(String, String, String)> = db::table("playlist_sync_status_logs")
            .select(["type", "status", "name"])
            .filter(
                col("playlist_sync_status_id").eq(sync_status_id)
                    & col("type").is_in(["group", "category", "channel"])
                    & col("status").is_in(["added", "removed"]),
            )
            .order_by(col("id").asc())
            .get()
            .await?;
        for (kind, plural) in [("group", "groups"), ("category", "categories"), ("channel", "channels")] {
            for status in ["added", "removed"] {
                let names: Vec<&str> = logs
                    .iter()
                    .filter(|(logged_kind, logged_status, _)| logged_kind == kind && logged_status == status)
                    .map(|(_, _, name)| name.as_str())
                    .collect();
                changes.insert(format!("{status}_{plural}"), json!(names.len()));
                changes.insert(format!("{status}_{kind}_names"), json!(names.join(" • ")));
            }
        }
    }

    Ok(Some(Subject {
        kind: target.kind,
        attributes,
        stats_time,
        changes,
    }))
}

/// `PostProcessLog::create()`.
async fn log(post_process: &PostProcess, name: &str, status: &str, message: &str) -> laravel::Result<()> {
    let now = app_time::to_second(app_time::now(&GeneralSettings::load().await?.timezone()));
    create!(PostProcessLog {
        post_process_id: post_process.id,
        name: name.to_owned(),
        kind: post_process.event.clone(),
        status: status.to_owned(),
        message: Some(message.to_owned()),
        created_at: Some(now),
        updated_at: Some(now),
    })
    .await?;
    Ok(())
}

/// The `finally`: only the newest `MAX_LOGS` logs are kept.
async fn prune_logs(post_process_id: i64) -> laravel::Result<()> {
    let count = PostProcessLog::query()
        .filter(PostProcessLog::post_process_id.eq(post_process_id))
        .count()
        .await?;
    if count <= MAX_LOGS {
        return Ok(());
    }
    let oldest = PostProcessLog::query()
        .filter(PostProcessLog::post_process_id.eq(post_process_id))
        .order_by(PostProcessLog::created_at.asc())
        .limit(count - MAX_LOGS)
        .pluck(PostProcessLog::id)
        .await?;
    PostProcessLog::query()
        .filter(PostProcessLog::id.is_in(oldest))
        .delete()
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subject(status: &str, sync_time: Option<f64>) -> Subject {
        Subject {
            kind: Kind::Playlist,
            attributes: Attributes {
                id: 7,
                uuid: "uuid".into(),
                name: "Synthetic Playlist".into(),
                url: None,
                status: status.into(),
                sync_time,
                user_id: Some(1),
            },
            stats_time: None,
            changes: Map::new(),
        }
    }

    fn holds(subject: &Subject, field: &str, operator: &str, value: Value) -> bool {
        condition_holds(&json!({"field": field, "operator": operator, "value": value}), subject)
    }

    #[test]
    fn evaluates_conditions_like_php() {
        let playlist = subject("completed", Some(12.0));
        assert!(holds(&playlist, "time", "greater_than", json!("1")));
        assert!(!holds(&playlist, "time", "is_empty", Value::Null));
        assert!(holds(&playlist, "id", "equals", json!("7")));
        assert!(holds(&playlist, "id", "equals", json!("7.0")));
        assert!(
            !holds(&playlist, "id", "contains", json!("7")),
            "an int is not a string"
        );
        assert!(holds(&playlist, "name", "starts_with", json!("Synthetic")));
        assert!(holds(&playlist, "status", "not_equals", json!("failed")));
        assert!(holds(&playlist, "url", "is_empty", Value::Null));
        assert!(
            holds(&playlist, "added_channels", "is_empty", Value::Null),
            "no sync log"
        );
        assert!(!holds(&playlist, "name", "unknown", json!("x")));
        assert!(!condition_holds(
            &json!({"field": "0", "operator": "equals"}),
            &playlist
        ));

        let mut synced = subject("completed", Some(1.0));
        synced.stats_time = Some(json!(12.5));
        assert!(
            holds(&synced, "time", "greater_than", json!("10")),
            "the sync's own duration wins"
        );

        assert!(conditions_met(Some(&json!([])), &playlist));
        assert!(!conditions_met(
            Some(&json!([{"field": "time", "operator": "is_empty"}])),
            &playlist
        ));
    }

    #[test]
    fn encodes_variables_like_php() {
        let mut variables: Array<Value> = Array::default();
        variables.set(Key::from_php_string("playlist name"), json!("Café / Bar"));
        variables.set(Key::from_php_string("duration"), json!(12.0));
        variables.set(Key::from_php_string("url"), Value::Null);
        variables.set(Key::from_php_string("id"), json!(7));
        assert_eq!(
            build_query(&variables, rawurlencode),
            "playlist%20name=Caf%C3%A9%20%2F%20Bar&duration=12&id=7"
        );
        assert_eq!(
            build_query(&variables, urlencode),
            "playlist+name=Caf%C3%A9+%2F+Bar&duration=12&id=7"
        );
        assert_eq!(
            json_object(&variables),
            r#"{"playlist name":"Caf\u00e9 \/ Bar","duration":12,"url":null,"id":7}"#
        );

        let mut list: Array<Value> = Array::default();
        list.set(Key::from_php_string("0"), json!(0.1 + 0.2));
        assert_eq!(json_object(&list), "[0.30000000000000004]");
        assert_eq!(build_query(&list, rawurlencode), "0=0.3");
    }

    #[test]
    fn keeps_the_urls_own_query_string() {
        assert_eq!(
            Request::get("http://hook.test/run?token=abc", "a=1").url,
            "http://hook.test/run?token=abc&a=1"
        );
        assert_eq!(
            Request::get("http://hook.test/run?token=abc", "").url,
            "http://hook.test/run?token=abc"
        );
        assert_eq!(
            Request::get("http://hook.test/run", "a=1").url,
            "http://hook.test/run?a=1"
        );
        assert_eq!(
            Request::get("http://hook.test/run?", "a=1").url,
            "http://hook.test/run?a=1"
        );
        assert_eq!(
            Request::get("http://hook.test/run#top", "a=1").url,
            "http://hook.test/run?a=1#top"
        );
    }

    #[test]
    fn merges_headers_like_guzzle() {
        let mut headers = vec![("Accept".to_owned(), "application/json".to_owned())];
        set_header(&mut headers, "accept".into(), "text/plain".into());
        set_header(&mut headers, "X-Token".into(), "one".into());
        set_header(&mut headers, "X-Token".into(), "two".into());
        assert_eq!(
            merged_headers(&headers),
            vec![
                ("Accept".to_owned(), "application/json, text/plain".to_owned()),
                ("X-Token".to_owned(), "two".to_owned()),
            ]
        );
    }

    #[test]
    fn script_bodies_trim_like_php() {
        assert_eq!(rtrim("done\n \0"), "done");
    }
}
