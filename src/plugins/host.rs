//! What a plugin's JavaScript reaches the editor through (`PluginExecutionContext`, and the
//! models and HTTP client a PHP plugin used directly): each call is one operation with JSON
//! arguments, checked against the permissions the trusted manifest declares and scoped to the
//! user the run is for (the acting admin, or a hook's playlist owner).

use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::time::ToSpan;
use serde_json::{Map, Value, json};

use crate::models::{Channel, ExtensionPluginRun, Playlist};

/// The most channels one `channels.list` call answers.
const MAX_LIST: i64 = 5000;

/// The largest file a plugin may write (`ctx.files.write`).
pub(super) const MAX_FILE_BYTES: usize = 20_000_000;

/// The channel columns a plugin reads.
const READABLE: &[&str] = &[
    "id",
    "playlist_id",
    "group_id",
    "group",
    "title",
    "title_custom",
    "name",
    "name_custom",
    "logo",
    "logo_internal",
    "channel",
    "sort",
    "enabled",
    "is_vod",
    "station_id",
    "stream_id",
    "stream_id_custom",
    "tvg_shift",
    "epg_channel_id",
    "tmdb_id",
    "imdb_id",
    "year",
    "lang",
    "country",
];

/// The channel columns a plugin may change, with the JSON kind each takes.
const WRITABLE: &[(&str, Kind)] = &[
    ("title_custom", Kind::Text),
    ("name_custom", Kind::Text),
    ("logo", Kind::Text),
    ("station_id", Kind::Text),
    ("stream_id_custom", Kind::Text),
    ("tvg_shift", Kind::Text),
    ("tmdb_id", Kind::Text),
    ("imdb_id", Kind::Text),
    ("enabled", Kind::Bool),
    ("channel", Kind::Int),
];

/// The channel columns a `channels.list` filter's `missing` may name.
const MISSABLE: &[&str] = &[
    "station_id",
    "logo",
    "tvg_shift",
    "tmdb_id",
    "imdb_id",
    "title_custom",
    "name_custom",
    "epg_channel_id",
];

#[derive(Clone, Copy)]
enum Kind {
    Text,
    Bool,
    Int,
}

/// A run's way into the editor.
pub struct Host {
    pub run_id: i64,
    pub plugin_id: String,
    pub user_id: Option<i64>,
    pub permissions: Vec<String>,
    pub dry_run: bool,
}

pub(super) type Answer = Result<Value, String>;

impl Host {
    fn require(&self, permission: &str) -> Result<(), String> {
        if self.permissions.iter().any(|held| held == permission) {
            Ok(())
        } else {
            Err(format!("This plugin didn't declare the [{permission}] permission."))
        }
    }

    pub(super) fn user(&self) -> Result<i64, String> {
        self.user_id
            .ok_or_else(|| "This run has no user, so it can't read or change records.".to_owned())
    }

    /// A plugin's file, under its own `plugin-data/<id>` folder (the manifest's data
    /// directory): a relative name of plain segments, never reaching outside it.
    fn file_path(&self, args: &Value) -> Result<String, String> {
        let name = args.get("name").and_then(Value::as_str).unwrap_or_default().trim();
        let valid = !name.is_empty()
            && name.len() <= 200
            && name.split('/').all(|segment| {
                !segment.is_empty()
                    && segment != "."
                    && segment != ".."
                    && segment
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            });
        if !valid {
            return Err(format!("[{name}] isn't a valid plugin file name."));
        }
        Ok(format!("plugin-data/{}/{name}", self.plugin_id))
    }

    /// Answers one operation.
    pub async fn call(&self, op: &str, args: Value) -> Answer {
        let failed = |error: laravel::Error| error.to_string();
        match op {
            "log" => self.log(&args).await.map_err(failed),
            "heartbeat" => self.heartbeat(&args).await.map_err(failed),
            "cancelled" => self.cancelled().await.map_err(failed).map(Value::Bool),
            "http" => {
                self.require("network_egress")?;
                http(&args).await
            }
            "playlists.liveChannels" => {
                self.require("db_read")?;
                self.live_channels(&args).await
            }
            "playlists.list" => {
                self.require("db_read")?;
                let user = self.user()?;
                let playlists = Playlist::query()
                    .filter(Playlist::user_id.eq(user))
                    .order_by(Playlist::name.asc())
                    .get()
                    .await
                    .map_err(failed)?;
                Ok(playlists
                    .into_iter()
                    .map(|playlist| json!({"id": playlist.id, "name": playlist.name, "uuid": playlist.uuid}))
                    .collect())
            }
            "channels.list" => {
                self.require("db_read")?;
                self.list_channels(&args).await
            }
            "channels.update" => {
                self.require("db_write")?;
                let mut row = args.get("fields").cloned().unwrap_or(Value::Object(Map::new()));
                if let Some(fields) = row.as_object_mut() {
                    fields.insert("id".to_owned(), args.get("id").cloned().unwrap_or(Value::Null));
                }
                self.update_channels(vec![row]).await
            }
            "channels.updateMany" => {
                self.require("db_write")?;
                let rows = args.get("rows").and_then(Value::as_array).cloned().unwrap_or_default();
                self.update_channels(rows).await
            }
            "channels.listOwned" => {
                self.require("db_read")?;
                self.list_owned_channels().await
            }
            "channels.create" => {
                self.require("db_write")?;
                self.create_channel(&args).await
            }
            "channels.updateOwned" => {
                self.require("db_write")?;
                self.update_owned_channel(&args).await
            }
            "channels.deleteOwned" => {
                self.require("db_write")?;
                self.delete_owned_channels(&args).await
            }
            "epg.channels" => {
                self.require("db_read")?;
                self.guide_channels(&args).await
            }
            "epg.ensure" => {
                self.require("db_write")?;
                self.ensure_epg(&args).await
            }
            "epg.upsertChannel" => {
                self.require("db_write")?;
                self.upsert_epg_channel(&args).await
            }
            "epg.deleteChannel" => {
                self.require("db_write")?;
                self.delete_epg_channel(&args).await
            }
            "epg.writeXmltv" => {
                self.require("db_write")?;
                self.write_xmltv(&args).await
            }
            "epg.delete" => {
                self.require("db_write")?;
                self.delete_epg().await
            }
            "jobs.epgMaps" => {
                self.require("db_read")?;
                self.playlist_maps(&args).await
            }
            "jobs.runEpgMap" | "jobs.probeLive" => {
                self.require("db_read")?;
                self.require("db_write")?;
                self.require("queue_jobs")?;
                self.require("playlist_jobs")?;
                if op == "jobs.probeLive" {
                    self.require("network_egress")?;
                    self.probe_live(&args).await
                } else {
                    self.run_map(&args).await
                }
            }
            "youtube.metadata" => {
                self.require("yt_dlp")?;
                self.youtube_metadata(&args).await
            }
            "state.read" => {
                self.require("db_read")?;
                self.read_state().await
            }
            "state.replace" => {
                self.require("db_read")?;
                self.require("db_write")?;
                self.replace_state(&args).await
            }
            "files.read" => {
                self.require("filesystem_read")?;
                let disk = laravel::storage::disk("local").map_err(failed)?;
                let path = self.file_path(&args)?;
                if !disk.exists(&path).await.map_err(failed)? {
                    return Ok(Value::Null);
                }
                let bytes = disk.get(&path).await.map_err(failed)?;
                Ok(Value::String(String::from_utf8_lossy(&bytes).into_owned()))
            }
            "files.write" => {
                self.require("filesystem_write")?;
                let path = self.file_path(&args)?;
                let contents = args.get("contents").and_then(Value::as_str).unwrap_or_default();
                if contents.len() > MAX_FILE_BYTES {
                    return Err(format!(
                        "A plugin file can't be larger than {} MB.",
                        MAX_FILE_BYTES / 1_000_000
                    ));
                }
                let disk = laravel::storage::disk("local").map_err(failed)?;
                disk.put(&path, contents.as_bytes().to_vec()).await.map_err(failed)?;
                Ok(Value::Null)
            }
            "files.delete" => {
                self.require("filesystem_write")?;
                let path = self.file_path(&args)?;
                let disk = laravel::storage::disk("local").map_err(failed)?;
                let existed = disk.exists(&path).await.map_err(failed)?;
                if existed {
                    disk.delete(&path).await.map_err(failed)?;
                }
                Ok(Value::Bool(existed))
            }
            other => Err(format!("Unknown host operation [{other}].")),
        }
    }

    async fn log(&self, args: &Value) -> laravel::Result<Value> {
        let level = args
            .get("level")
            .and_then(Value::as_str)
            .filter(|level| matches!(*level, "debug" | "info" | "warning" | "error"))
            .unwrap_or("info");
        let message: String = args
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .chars()
            .take(10_000)
            .collect();
        let context = args
            .get("context")
            .filter(|context| !context.is_null())
            .cloned()
            .unwrap_or(json!({}));
        let encoded = context.to_string();
        let now = laravel::now();
        db::table("extension_plugin_run_logs")
            .insert(
                Values::new()
                    .set("extension_plugin_run_id", self.run_id)
                    .set("level", level)
                    .set("message", message)
                    .set("context", db::raw!("{encoded}::json"))
                    .set("created_at", now.clone())
                    .set("updated_at", now),
            )
            .await?;
        Ok(Value::Null)
    }

    /// `PluginExecutionContext::heartbeat()`: the run's progress, and whether it was asked to stop.
    async fn heartbeat(&self, args: &Value) -> laravel::Result<Value> {
        let mut values = Values::new().set("last_heartbeat_at", laravel::now());
        if let Some(progress) = args.get("progress").and_then(Value::as_f64) {
            values = values.set("progress", progress.clamp(0.0, 100.0).round() as i16);
        }
        if let Some(message) = args.get("message").and_then(Value::as_str) {
            values = values.set("progress_message", message);
        }
        db::table("extension_plugin_runs")
            .filter(col("id").eq(self.run_id))
            .update(values)
            .await?;
        Ok(json!({"cancelled": self.cancelled().await?}))
    }

    async fn cancelled(&self) -> laravel::Result<bool> {
        Ok(ExtensionPluginRun::query()
            .filter(ExtensionPluginRun::id.eq(self.run_id))
            .value(ExtensionPluginRun::cancel_requested)
            .await?
            .unwrap_or(false))
    }

    /// The user's playlist, or an error naming it.
    pub(super) async fn owned_playlist(&self, id: i64) -> Result<(), String> {
        let user = self.user()?;
        let owned = Playlist::query()
            .filter(Playlist::id.eq(id))
            .filter(Playlist::user_id.eq(user))
            .exists()
            .await
            .map_err(|error| error.to_string())?;
        if owned {
            Ok(())
        } else {
            Err(format!("Playlist #{id} isn't one of this user's playlists."))
        }
    }

    async fn list_channels(&self, args: &Value) -> Answer {
        let Some(playlist_id) = args.get("playlist_id").and_then(Value::as_i64) else {
            return Err("channels.list needs a [playlist_id].".to_owned());
        };
        self.owned_playlist(playlist_id).await?;
        let mut query = Channel::query().filter(Channel::playlist_id.eq(playlist_id));
        if let Some(enabled) = args.get("enabled").and_then(Value::as_bool) {
            query = query.filter(Channel::enabled.eq(enabled));
        }
        if let Some(is_vod) = args.get("is_vod").and_then(Value::as_bool) {
            query = query.filter(Channel::is_vod.eq(is_vod));
        }
        if let Some(group_id) = args.get("group_id").and_then(Value::as_i64) {
            query = query.filter(Channel::group_id.eq(group_id));
        }
        if let Some(column) = args.get("missing").and_then(Value::as_str) {
            if !MISSABLE.contains(&column) {
                return Err(format!("channels.list can't filter on a missing [{column}]."));
            }
            query = if column == "epg_channel_id" {
                query.filter(col(column).is_null())
            } else {
                query.filter(col(column).is_null() | col(column).eq(""))
            };
        }
        if let Some(after) = args.get("after_id").and_then(Value::as_i64) {
            query = query.filter(Channel::id.gt(after));
        }
        let limit = args
            .get("limit")
            .and_then(Value::as_i64)
            .unwrap_or(MAX_LIST)
            .clamp(1, MAX_LIST);
        let channels = query
            .order_by(Channel::id.asc())
            .limit(limit as u64)
            .get()
            .await
            .map_err(|error| error.to_string())?;
        Ok(channels
            .into_iter()
            .map(|channel| {
                let full = serde_json::to_value(&channel).unwrap_or_default();
                let row: Map<String, Value> = READABLE
                    .iter()
                    .map(|column| ((*column).to_owned(), full.get(*column).cloned().unwrap_or(Value::Null)))
                    .collect();
                Value::Object(row)
            })
            .collect::<Vec<Value>>()
            .into())
    }

    /// Changes channels in the user's playlists. A dry run checks them and writes nothing.
    async fn update_channels(&self, rows: Vec<Value>) -> Answer {
        let user = self.user()?;
        let mut changes = Vec::with_capacity(rows.len());
        for row in rows {
            let Some(id) = row.get("id").and_then(Value::as_i64) else {
                return Err("Each channel change needs its [id].".to_owned());
            };
            let mut values = Values::new();
            let mut any = false;
            for (column, value) in row.as_object().into_iter().flatten() {
                if column == "id" {
                    continue;
                }
                let Some((_, kind)) = WRITABLE.iter().find(|(name, _)| name == column) else {
                    return Err(format!("Plugins can't change a channel's [{column}]."));
                };
                values = match (kind, value) {
                    (_, Value::Null) => values.set(column.as_str(), Option::<String>::None),
                    (Kind::Text, Value::String(text)) => values.set(column.as_str(), text.clone()),
                    (Kind::Text, Value::Number(number)) => values.set(column.as_str(), number.to_string()),
                    (Kind::Bool, Value::Bool(flag)) => values.set(column.as_str(), *flag),
                    (Kind::Int, Value::Number(number)) if number.as_i64().is_some() => {
                        values.set(column.as_str(), number.as_i64().unwrap_or_default() as i32)
                    }
                    _ => return Err(format!("A channel's [{column}] can't be set to {value}.")),
                };
                any = true;
            }
            if any {
                changes.push((id, values));
            }
        }
        let ids: Vec<i64> = changes.iter().map(|(id, _)| *id).collect();
        let owned = Channel::query()
            .filter(Channel::id.is_in(ids.clone()))
            .filter(Channel::user_id.eq(user))
            .count()
            .await
            .map_err(|error| error.to_string())?;
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        if owned as usize != unique.len() {
            return Err("Some of those channels aren't in this user's playlists.".to_owned());
        }
        if self.dry_run {
            return Ok(json!({"updated": 0, "dry_run": true}));
        }
        let now = laravel::now();
        for (id, values) in changes.iter().cloned() {
            db::table("channels")
                .filter(col("id").eq(id))
                .update(values.set("updated_at", now.clone()))
                .await
                .map_err(|error| error.to_string())?;
        }
        Ok(json!({"updated": changes.len(), "dry_run": false}))
    }
}

/// `Http::timeout()->send()`: a request to anywhere the plugin names (its own LAN services
/// included, as PHP plugins could), answered whatever its status.
async fn http(args: &Value) -> Answer {
    let Some(url) = args.get("url").and_then(Value::as_str) else {
        return Err("http needs a [url].".to_owned());
    };
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("http only requests http and https URLs, not [{url}]."));
    }
    let method = args
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET")
        .to_uppercase();
    let mut request = match method.as_str() {
        "GET" => client::get(url),
        "POST" => client::post(url),
        "PUT" => client::put(url),
        "PATCH" => client::patch(url),
        "DELETE" => client::delete(url),
        "HEAD" => client::head(url),
        other => return Err(format!("http doesn't send [{other}] requests.")),
    };
    let timeout = args.get("timeout").and_then(Value::as_i64).unwrap_or(30).clamp(1, 120);
    request = request.timeout(timeout.seconds());
    for (name, value) in args.get("headers").and_then(Value::as_object).into_iter().flatten() {
        if let Some(value) = value.as_str() {
            request = request.header(name, value);
        }
    }
    if let Some(body) = args.get("json").filter(|body| !body.is_null()) {
        request = request.json(body);
    } else if let Some(body) = args.get("body").and_then(Value::as_str) {
        let content_type = args
            .pointer("/headers/Content-Type")
            .or_else(|| args.pointer("/headers/content-type"))
            .and_then(Value::as_str)
            .unwrap_or("text/plain")
            .to_owned();
        request = request.body(body.to_owned(), content_type);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("The request to {url} failed: {error}"))?;
    let headers: Map<String, Value> = response
        .headers()
        .iter()
        .filter_map(|(name, value)| Some((name.as_str().to_owned(), Value::String(value.to_str().ok()?.to_owned()))))
        .collect();
    Ok(json!({
        "status": response.status().as_u16(),
        "ok": response.successful(),
        "headers": headers,
        "body": response.text(),
    }))
}
