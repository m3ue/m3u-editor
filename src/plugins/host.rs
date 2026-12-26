//! What a plugin's JavaScript reaches the editor through (`PluginExecutionContext`, and the
//! models and HTTP client a PHP plugin used directly): each call is one operation with JSON
//! arguments, checked against the permissions the trusted manifest declares and scoped to the
//! user the run is for (the acting admin, or a hook's playlist owner).

use std::collections::{BTreeSet, HashMap};

use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::numeric::Decimal;
use laravel::time::ToSpan;
use serde_json::{Map, Value, json};

use super::inventory::channel_revision;
use crate::models::{Channel, EpgChannel, ExtensionPluginRun, Group, Playlist};
use crate::playlist::channels::UPDATE_BATCH;

/// The largest file a plugin may write (`ctx.files.write`).
pub(super) const MAX_FILE_BYTES: usize = 20_000_000;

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
    ("sort", Kind::Decimal),
    ("epg_channel_id", Kind::EpgChannel),
    ("group_id", Kind::Group),
];

#[derive(Clone, Copy)]
enum Kind {
    Text,
    Bool,
    Int,
    Decimal,
    /// A channel of one of the user's guides, or null.
    EpgChannel,
    /// A group of the channel's own playlist and kind (live or VOD).
    Group,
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

    /// What asking for one of the editor's own jobs takes.
    fn require_jobs(&self) -> Result<(), String> {
        ["db_read", "db_write", "queue_jobs", "playlist_jobs"]
            .into_iter()
            .try_for_each(|permission| self.require(permission))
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
            "playlists.get" => {
                self.require("db_read")?;
                self.playlist(&args).await
            }
            "customPlaylists.list" => {
                self.require("db_read")?;
                self.list_custom_playlists().await
            }
            "mergedPlaylists.list" => {
                self.require("db_read")?;
                self.list_merged_playlists().await
            }
            "groups.list" => {
                self.require("db_read")?;
                self.list_groups(&args).await
            }
            "streamProfiles.list" => {
                self.require("db_read")?;
                self.list_stream_profiles().await
            }
            "epgs.list" => {
                self.require("db_read")?;
                self.list_guides().await
            }
            "epgs.channels" => {
                self.require("db_read")?;
                self.guide_channels(&args).await
            }
            "epgs.programmes" => {
                self.require("db_read")?;
                self.guide_programmes(&args).await
            }
            "epgs.updateProgrammes" => {
                self.require("db_write")?;
                self.update_programmes(&args).await
            }
            "channels.get" => {
                self.require("db_read")?;
                self.get_channel(&args).await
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
            "jobs.scrubbers" => {
                self.require("db_read")?;
                self.playlist_scrubbers(&args).await
            }
            "jobs.runEpgMap" => {
                self.require_jobs()?;
                self.run_map(&args).await
            }
            "jobs.runScrubber" => {
                self.require_jobs()?;
                self.require("network_egress")?;
                self.run_scrubber(&args).await
            }
            "jobs.probeLive" => {
                self.require_jobs()?;
                self.require("network_egress")?;
                self.probe_live(&args).await
            }
            "youtube.metadata" => {
                self.require("yt_dlp")?;
                self.youtube_metadata(&args).await
            }
            "state.read" => {
                self.require("plugin_state")?;
                self.read_state().await
            }
            "state.replace" => {
                self.require("plugin_state")?;
                self.replace_state(&args).await
            }
            "store.get" => {
                self.require("plugin_state")?;
                self.store_get(&args).await
            }
            "store.set" => {
                self.require("plugin_state")?;
                self.store_set(&args).await
            }
            "store.delete" => {
                self.require("plugin_state")?;
                self.store_delete(&args).await
            }
            "locks.acquire" => self.acquire_lock(&args).await,
            "locks.release" => self.release_lock(&args).await,
            "tmdb.info" => {
                self.require("tmdb")?;
                self.tmdb_info().await
            }
            "tmdb.get" => {
                self.require("tmdb")?;
                self.tmdb_get(&args).await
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
    pub(super) async fn owned_playlist(&self, id: i64) -> Result<Playlist, String> {
        let user = self.user()?;
        Playlist::query()
            .filter(Playlist::id.eq(id) & Playlist::user_id.eq(user))
            .first()
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("Playlist #{id} isn't one of this user's playlists."))
    }

    /// Changes channels in the user's playlists, all of them or none. A dry run checks them and
    /// writes nothing.
    async fn update_channels(&self, rows: Vec<Value>) -> Answer {
        let user = self.user()?;
        let guarded = rows.iter().any(|row| row.get("if_revision").is_some());
        let mut revisions = HashMap::new();
        let mut changes = Vec::with_capacity(rows.len());
        // The guide channels and the groups the changes point at, checked once each
        let mut guide_channels = BTreeSet::new();
        let mut moves = Vec::new();
        for row in rows {
            let Some(id) = row.get("id").and_then(Value::as_i64) else {
                return Err("Each channel change needs its [id].".to_owned());
            };
            if guarded {
                let revision = row["if_revision"]
                    .as_str()
                    .filter(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()))
                    .ok_or("Each channel change needs a valid [if_revision].")?;
                if revisions.insert(id, revision.to_owned()).is_some() {
                    return Err("A guarded batch can change each channel only once.".to_owned());
                }
            }
            let mut values = Values::new();
            let mut any = false;
            for (column, value) in row.as_object().into_iter().flatten() {
                if column == "id" || column == "if_revision" {
                    continue;
                }
                let Some((column, kind)) = WRITABLE.iter().find(|(name, _)| name == column) else {
                    return Err(format!("Plugins can't change a channel's [{column}]."));
                };
                values = match (kind, value) {
                    (Kind::Text, Value::Null) => values.set(*column, Option::<String>::None),
                    (Kind::Text, Value::String(text)) => values.set(*column, text.clone()),
                    (Kind::Text, Value::Number(number)) => values.set(*column, number.to_string()),
                    (Kind::Bool, Value::Bool(flag)) => values.set(*column, *flag),
                    (Kind::Int, Value::Null) => values.set(*column, Option::<i32>::None),
                    (Kind::Int, Value::Number(number)) if number.as_i64().is_some() => {
                        values.set(*column, number.as_i64().unwrap_or_default() as i32)
                    }
                    (Kind::Decimal, Value::Null) => values.set(*column, Option::<Decimal>::None),
                    (Kind::Decimal, Value::Number(number)) if number.to_string().parse::<Decimal>().is_ok() => {
                        values.set(*column, number.to_string().parse::<Decimal>().unwrap_or_default())
                    }
                    (Kind::EpgChannel, Value::Null) => values.set(*column, Option::<i64>::None),
                    (Kind::EpgChannel, Value::Number(number)) if number.as_i64().is_some() => {
                        let guide_channel = number.as_i64().unwrap_or_default();
                        guide_channels.insert(guide_channel);
                        values.set(*column, guide_channel)
                    }
                    (Kind::Group, Value::Number(number)) if number.as_i64().is_some() => {
                        // Set once the group is known to fit the channel, with its name
                        moves.push((changes.len(), number.as_i64().unwrap_or_default()));
                        values
                    }
                    _ => return Err(format!("A channel's [{column}] can't be set to {value}.")),
                };
                any = true;
            }
            if guarded && !any {
                return Err("A guarded change needs at least one channel field.".to_owned());
            }
            if any {
                changes.push(Change {
                    id,
                    values,
                    maps: row.get("epg_channel_id").is_some(),
                });
            }
        }

        db::transaction(async |_| {
            let channels = Self::channels_for_update(user, &changes, &revisions).await?;
            self.check_guide_channels(user, guide_channels).await?;
            self.move_to_groups(user, &moves, &channels, &mut changes).await?;
            if self.dry_run {
                return Ok(());
            }

            changes.sort_by_key(|change| change.id);
            let now = laravel::now();
            for change in &changes {
                let updated = db::table("channels")
                    .filter(col("id").eq(change.id) & col("user_id").eq(user))
                    .update(change.values.clone().set("updated_at", now.clone()))
                    .await?;
                if updated != 1 {
                    return Err(laravel::Error::msg("Channel unavailable. Read the channels again."));
                }
            }
            Ok(())
        })
        .await
        .map_err(|error: laravel::Error| error.to_string())?;
        if self.dry_run {
            return Ok(json!({"updated": 0, "dry_run": true}));
        }
        let updated = changes.len();
        let mapped: Vec<i64> = changes
            .iter()
            .filter(|change| change.maps)
            .map(|change| change.id)
            .collect();
        crate::playlist::output::epg::clear_cache_for_channel_ids(&mapped)
            .await
            .map_err(|error| error.to_string())?;
        Ok(json!({"updated": updated, "dry_run": false}))
    }

    async fn channels_for_update(
        user: i64,
        changes: &[Change],
        revisions: &HashMap<i64, String>,
    ) -> laravel::Result<HashMap<i64, (Option<i64>, bool)>> {
        let ids: BTreeSet<i64> = changes.iter().map(|change| change.id).collect();
        let guarded = !revisions.is_empty();
        let page = if guarded {
            super::inventory::MAX_LIST_WITH as usize
        } else {
            UPDATE_BATCH
        };
        let mut channels = HashMap::with_capacity(ids.len());
        for chunk in ids.into_iter().collect::<Vec<_>>().chunks(page) {
            if guarded {
                // Read in the same order as other writers. Keep all locks until
                // every revision and reference in the batch has been checked.
                let owned = Channel::query()
                    .filter(Channel::id.is_in(chunk.iter().copied()) & Channel::user_id.eq(user))
                    .filter(Channel::is_aio_failover_clone.eq(false))
                    .order_by(Channel::id.asc())
                    .lock_for_update()
                    .get()
                    .await?;
                for channel in owned {
                    if channel_revision(&channel)? != revisions[&channel.id] {
                        return Err(laravel::Error::msg(
                            "Channel metadata changed. Read the channels again.",
                        ));
                    }
                    channels.insert(channel.id, (channel.playlist_id, channel.is_vod.unwrap_or(false)));
                }
            } else {
                let owned: Vec<(i64, Option<i64>, Option<bool>)> = db::table("channels")
                    .filter(col("id").is_in(chunk.iter().copied()) & col("user_id").eq(user))
                    .select(["id", "playlist_id", "is_vod"])
                    .get()
                    .await?;
                channels.extend(
                    owned
                        .into_iter()
                        .map(|(id, playlist, vod)| (id, (playlist, vod.unwrap_or(false)))),
                );
            }
        }
        if changes.iter().any(|change| !channels.contains_key(&change.id)) {
            return Err(laravel::Error::msg(
                "Some of those channels aren't in this user's playlists.",
            ));
        }
        Ok(channels)
    }

    async fn check_guide_channels(&self, user: i64, ids: BTreeSet<i64>) -> laravel::Result<()> {
        for chunk in ids.into_iter().collect::<Vec<_>>().chunks(UPDATE_BATCH) {
            let owned = EpgChannel::query()
                .filter(EpgChannel::id.is_in(chunk.iter().copied()) & EpgChannel::user_id.eq(user))
                .order_by(EpgChannel::id.asc())
                .shared_lock()
                .pluck(EpgChannel::id)
                .await?;
            if owned.len() != chunk.len() {
                return Err(laravel::Error::msg(
                    "Some of those EPG channels aren't in this user's guides.",
                ));
            }
        }
        Ok(())
    }

    /// Sets the group (and its name, which the channel repeats) on each change that moves its
    /// channel: only to a group of the channel's own playlist and kind, never to a merged one.
    async fn move_to_groups(
        &self,
        user: i64,
        moves: &[(usize, i64)],
        channels: &HashMap<i64, (Option<i64>, bool)>,
        changes: &mut [Change],
    ) -> laravel::Result<()> {
        let ids: BTreeSet<i64> = moves.iter().map(|(_, group)| *group).collect();
        let mut groups = HashMap::with_capacity(ids.len());
        for chunk in ids.into_iter().collect::<Vec<_>>().chunks(UPDATE_BATCH) {
            let found = Group::query()
                .filter(Group::id.is_in(chunk.iter().copied()) & Group::user_id.eq(user))
                .filter(Group::deleted_at.is_null() & Group::is_merged.eq(false))
                .order_by(Group::id.asc())
                .shared_lock()
                .get()
                .await?;
            groups.extend(found.into_iter().map(|group| (group.id, group)));
        }
        for (index, group_id) in moves {
            let change = &mut changes[*index];
            let (playlist, vod) = channels[&change.id];
            let group = groups.get(group_id).filter(|group| {
                playlist.is_some() && group.playlist_id == playlist && (group.kind.as_deref() == Some("vod")) == vod
            });
            let Some(group) = group else {
                return Err(laravel::Error::msg(format!(
                    "Channel #{} can't move to group #{group_id}.",
                    change.id
                )));
            };
            change.values = std::mem::take(&mut change.values)
                .set("group_id", group.id)
                .set("group", group.name.clone());
        }
        Ok(())
    }
}

/// One channel's changes.
struct Change {
    id: i64,
    values: Values,
    /// Whether its guide match changes, which its playlists' cached guides show.
    maps: bool,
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
