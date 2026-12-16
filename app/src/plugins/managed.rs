//! The records a plugin makes and keeps for itself (what YouTubearr's PHP class did through the
//! models): custom channels marked with its id in their `info`, and one EPG of its own whose
//! XMLTV file it writes. A plugin only ever lists, changes or deletes the records it made, and
//! only the run's user's.

use laravel::db::{self, Builder, Values, col};
use serde_json::{Map, Value, json};

use super::host::{Answer, Host};
use crate::models::{Channel, Epg};

/// The channel columns `channels.listOwned` answers.
const OWNED_COLUMNS: &[&str] = &[
    "id",
    "title",
    "url",
    "channel",
    "sort",
    "logo_internal",
    "epg_channel_id",
    "playlist_id",
    "custom_playlist_id",
    "group_id",
    "info",
    "created_at",
];

/// `App\Models\Channel`, the morph a channel's group tag links by.
const CHANNEL_MORPH: &str = "App\\Models\\Channel";

/// The URL that marks a plugin's own EPG (YouTubearr's PHP class used `https://youtubearr.local/epg`,
/// so an upgraded install keeps its EPG). It never syncs: `auto_sync` is off.
fn epg_marker(plugin_id: &str) -> String {
    format!("https://{plugin_id}.local/epg")
}

fn failed(error: laravel::Error) -> String {
    error.to_string()
}

fn int(args: &Value, key: &str) -> Option<i64> {
    args.get(key).and_then(|value| {
        value
            .as_i64()
            .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
    })
}

fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

/// A `numeric` column's value (the channel's `sort`).
fn decimal(value: f64) -> laravel::numeric::Decimal {
    laravel::numeric::Decimal::try_from(value).unwrap_or_default()
}

fn jsonb(value: &Value) -> db::Raw {
    let encoded = value.to_string();
    db::raw!("{encoded}::jsonb")
}

impl Host {
    /// The plugin's own channels: their `info.plugin` is its id.
    fn owned_channels(&self, user: i64) -> Builder<Channel> {
        Channel::query()
            .filter(Channel::user_id.eq(user))
            .filter(db::expr(db::raw!("channels.info->>'plugin'")).eq(self.plugin_id.clone()))
    }

    /// One of the plugin's own channels, or an error naming it.
    async fn owned_channel(&self, user: i64, id: i64) -> Result<Channel, String> {
        self.owned_channels(user)
            .filter(Channel::id.eq(id))
            .first()
            .await
            .map_err(failed)?
            .ok_or_else(|| format!("Channel #{id} isn't one this plugin made."))
    }

    /// `info` with the plugin's marker kept, whatever the plugin sent.
    fn marked_info(&self, info: Option<&Value>) -> Value {
        let mut info = info.and_then(Value::as_object).cloned().unwrap_or_default();
        info.insert("plugin".to_owned(), Value::String(self.plugin_id.clone()));
        Value::Object(info)
    }

    async fn owned_table_id(&self, table: &str, id: i64) -> Result<(), String> {
        let user = self.user()?;
        let owned = db::table(table)
            .filter(col("id").eq(id))
            .filter(col("user_id").eq(user))
            .exists()
            .await
            .map_err(failed)?;
        if owned {
            Ok(())
        } else {
            Err(format!(
                "That {} isn't one of this user's.",
                table.trim_end_matches('s').replace('_', " ")
            ))
        }
    }

    pub(super) async fn list_owned_channels(&self) -> Answer {
        let user = self.user()?;
        let channels = self
            .owned_channels(user)
            .order_by(Channel::channel.asc())
            .order_by(Channel::id.asc())
            .get()
            .await
            .map_err(failed)?;
        Ok(channels
            .into_iter()
            .map(|channel| {
                let full = serde_json::to_value(&channel).unwrap_or_default();
                let row: Map<String, Value> = OWNED_COLUMNS
                    .iter()
                    .map(|column| ((*column).to_owned(), full.get(*column).cloned().unwrap_or(Value::Null)))
                    .collect();
                Value::Object(row)
            })
            .collect::<Vec<Value>>()
            .into())
    }

    /// `Channel::create()` for a custom channel in one of the user's playlists (in its group of
    /// that name, made if it's missing) or custom playlists (linked, and tagged with that group).
    pub(super) async fn create_channel(&self, args: &Value) -> Answer {
        let user = self.user()?;
        let title = text(args, "title").map(str::trim).filter(|title| !title.is_empty());
        let Some(title) = title else {
            return Err("channels.create needs a [title].".to_owned());
        };
        let Some(url) = text(args, "url").filter(|url| url.starts_with("http://") || url.starts_with("https://"))
        else {
            return Err("channels.create needs an http or https [url].".to_owned());
        };
        let playlist_id = int(args, "playlist_id").filter(|id| *id > 0);
        let custom_playlist_id = int(args, "custom_playlist_id").filter(|id| *id > 0);
        if let Some(id) = playlist_id {
            self.owned_table_id("playlists", id).await?;
        }
        if let Some(id) = custom_playlist_id {
            self.owned_table_id("custom_playlists", id).await?;
        }
        let stream_profile_id = int(args, "stream_profile_id").filter(|id| *id > 0);
        if let Some(id) = stream_profile_id {
            self.owned_table_id("stream_profiles", id).await?;
        }
        let epg_channel_id = int(args, "epg_channel_id").filter(|id| *id > 0);
        if let Some(id) = epg_channel_id {
            self.owned_epg_channel(id).await?;
        }
        if self.dry_run {
            return Ok(json!({"id": null, "dry_run": true}));
        }
        let group = text(args, "group").map(str::trim).filter(|group| !group.is_empty());
        let group_id = match (playlist_id, group) {
            (Some(playlist_id), Some(group)) => Some(self.group_in(user, playlist_id, group).await?),
            _ => None,
        };
        let number = args.get("channel").and_then(Value::as_f64).unwrap_or(0.0);
        let sort = args.get("sort").and_then(Value::as_f64).unwrap_or(number);
        let now = laravel::now();
        let values = Values::new()
            .set("uuid", laravel::str::uuid7().to_string())
            .set("title", title)
            .set("url", url)
            .set("channel", number as i32)
            .set("sort", decimal(sort))
            .set("is_custom", true)
            .set("is_vod", false)
            .set("enabled", true)
            .set("shift", 0)
            .set("logo_internal", text(args, "logo").unwrap_or_default())
            .set("logo_type", "channel")
            .set(
                "enable_proxy",
                args.get("proxy").and_then(Value::as_bool).unwrap_or(false),
            )
            .set("user_id", user)
            .set("group_id", group_id)
            .set("stream_profile_id", stream_profile_id)
            .set("playlist_id", playlist_id)
            .set(
                "custom_playlist_id",
                custom_playlist_id.filter(|_| playlist_id.is_none()),
            )
            .set("epg_channel_id", epg_channel_id)
            .set("info", jsonb(&self.marked_info(args.get("info"))))
            .set("created_at", now.clone())
            .set("updated_at", now);
        let id: i64 = db::table("channels")
            .insert_get_id(values, "id")
            .await
            .map_err(failed)?;
        if let Some(custom_playlist_id) = custom_playlist_id {
            // `syncWithoutDetaching()`, then the group's tag (made, and linked to the custom
            // playlist, when it's new)
            db::table("channel_custom_playlist")
                .insert(
                    Values::new()
                        .set("channel_id", id)
                        .set("custom_playlist_id", custom_playlist_id),
                )
                .await
                .map_err(failed)?;
            if let Some(group) = group {
                self.tag_in(custom_playlist_id, id, group).await.map_err(failed)?;
            }
        }
        Ok(json!({"id": id, "dry_run": false}))
    }

    /// `Group::firstOrCreate(['name', 'user_id', 'playlist_id'])`.
    async fn group_in(&self, user: i64, playlist_id: i64, name: &str) -> Result<i64, String> {
        let existing = db::table("groups")
            .filter(col("user_id").eq(user))
            .filter(col("playlist_id").eq(playlist_id))
            .filter(col("name").eq(name))
            .filter(col("deleted_at").is_null())
            .value::<i64>("id")
            .await
            .map_err(failed)?;
        if let Some(id) = existing {
            return Ok(id);
        }
        let now = laravel::now();
        db::table("groups")
            .insert_get_id(
                Values::new()
                    .set("name", name)
                    .set("name_internal", name)
                    .set("user_id", user)
                    .set("playlist_id", playlist_id)
                    .set("created_at", now.clone())
                    .set("updated_at", now),
                "id",
            )
            .await
            .map_err(failed)
    }

    /// The custom playlist's group tag of that name (made and linked when it's missing), on the channel.
    async fn tag_in(&self, custom_playlist_id: i64, channel_id: i64, name: &str) -> laravel::Result<()> {
        let Some(uuid) = db::table("custom_playlists")
            .filter(col("id").eq(custom_playlist_id))
            .value::<String>(db::raw!("uuid::text"))
            .await?
        else {
            return Ok(());
        };
        let tag = crate::custom_playlist::auto_sync::find_or_create_tag(name, &uuid).await?;
        crate::custom_playlist::auto_sync::attach_tag(custom_playlist_id, tag).await?;
        crate::custom_playlist::auto_sync::attach_tag_to(CHANNEL_MORPH, channel_id, tag).await
    }

    /// Changes one of the plugin's own channels: its title, logo, number, EPG channel or `info`.
    pub(super) async fn update_owned_channel(&self, args: &Value) -> Answer {
        let user = self.user()?;
        let Some(id) = int(args, "id") else {
            return Err("channels.updateOwned needs the channel's [id].".to_owned());
        };
        let channel = self.owned_channel(user, id).await?;
        let fields = args
            .get("fields")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut values = Values::new();
        let mut any = false;
        for (column, value) in &fields {
            values = match column.as_str() {
                "title" => match value.as_str().map(str::trim).filter(|title| !title.is_empty()) {
                    Some(title) => values.set("title", title),
                    None => return Err("A channel's [title] can't be empty.".to_owned()),
                },
                "logo" => values.set("logo_internal", value.as_str().unwrap_or_default()),
                "channel" => match value.as_f64() {
                    Some(number) => values.set("channel", number as i32),
                    None => return Err("A channel's [channel] must be a number.".to_owned()),
                },
                "sort" => match value.as_f64() {
                    Some(sort) => values.set("sort", decimal(sort)),
                    None => return Err("A channel's [sort] must be a number.".to_owned()),
                },
                "epg_channel_id" => match value.as_i64() {
                    Some(epg_channel_id) => {
                        self.owned_epg_channel(epg_channel_id).await?;
                        values.set("epg_channel_id", Some(epg_channel_id))
                    }
                    None if value.is_null() => values.set("epg_channel_id", Option::<i64>::None),
                    None => return Err("A channel's [epg_channel_id] must be an id.".to_owned()),
                },
                "info" => values.set("info", jsonb(&self.marked_info(Some(value)))),
                other => return Err(format!("Plugins can't change their channel's [{other}].")),
            };
            any = true;
        }
        if !any || self.dry_run {
            return Ok(json!({"updated": 0, "dry_run": self.dry_run}));
        }
        db::table("channels")
            .filter(col("id").eq(channel.id))
            .update(values.set("updated_at", laravel::now()))
            .await
            .map_err(failed)?;
        Ok(json!({"updated": 1, "dry_run": false}))
    }

    /// Deletes some of the plugin's own channels (with what deleting a channel cleans up).
    pub(super) async fn delete_owned_channels(&self, args: &Value) -> Answer {
        let user = self.user()?;
        let ids: Vec<i64> = args
            .get("ids")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_i64)
            .collect();
        let owned: Vec<i64> = self
            .owned_channels(user)
            .filter(Channel::id.is_in(ids.clone()))
            .pluck(Channel::id)
            .await
            .map_err(failed)?;
        if owned.len() != ids.len() {
            return Err("Some of those channels aren't ones this plugin made.".to_owned());
        }
        if self.dry_run || owned.is_empty() {
            return Ok(json!({"deleted": 0, "dry_run": self.dry_run}));
        }
        crate::playlist::channels::delete(&owned).await.map_err(failed)?;
        Ok(json!({"deleted": owned.len(), "dry_run": false}))
    }

    /// The plugin's own EPG for the run's user, if it has one.
    async fn own_epg(&self) -> Result<Option<Epg>, String> {
        let user = self.user()?;
        Epg::query()
            .filter(Epg::user_id.eq(user))
            .filter(Epg::url.eq(epg_marker(&self.plugin_id)))
            .first()
            .await
            .map_err(failed)
    }

    async fn require_own_epg(&self) -> Result<Epg, String> {
        self.own_epg()
            .await?
            .ok_or_else(|| "This plugin hasn't made its EPG yet (ctx.epg.ensure()).".to_owned())
    }

    /// One of the plugin's EPG's channels, or an error.
    async fn owned_epg_channel(&self, id: i64) -> Result<(), String> {
        let epg = self.require_own_epg().await?;
        let owned = db::table("epg_channels")
            .filter(col("id").eq(id))
            .filter(col("epg_id").eq(epg.id))
            .exists()
            .await
            .map_err(failed)?;
        if owned {
            Ok(())
        } else {
            Err(format!("EPG channel #{id} isn't in this plugin's EPG."))
        }
    }

    /// `Epg::firstOrCreate()`: the plugin's EPG, made (named `name`) when it's missing. It reads the
    /// XMLTV file the plugin writes and never syncs from a URL.
    pub(super) async fn ensure_epg(&self, args: &Value) -> Answer {
        let user = self.user()?;
        if let Some(epg) = self.own_epg().await? {
            return Ok(json!({"id": epg.id, "uuid": epg.uuid.to_string(), "created": false}));
        }
        if self.dry_run {
            return Ok(json!({"id": null, "uuid": null, "created": false, "dry_run": true}));
        }
        let name = text(args, "name")
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(self.plugin_id.as_str());
        let uuid = laravel::str::uuid7();
        let now = laravel::now();
        let id: i64 = db::table("epgs")
            .insert_get_id(
                Values::new()
                    .set("name", name)
                    .set("user_id", user)
                    .set("uuid", uuid)
                    .set("url", epg_marker(&self.plugin_id))
                    .set("source_type", "url")
                    .set("status", "pending")
                    .set("is_cached", false)
                    .set("auto_sync", false)
                    .set("synced", now.clone())
                    .set("created_at", now.clone())
                    .set("updated_at", now),
                "id",
            )
            .await
            .map_err(failed)?;
        Ok(json!({"id": id, "uuid": uuid.to_string(), "created": true}))
    }

    /// `EpgChannel::updateOrCreate()` in the plugin's EPG, by its XMLTV channel id.
    pub(super) async fn upsert_epg_channel(&self, args: &Value) -> Answer {
        let user = self.user()?;
        let epg = self.require_own_epg().await?;
        let Some(channel_id) = text(args, "channel_id").map(str::trim).filter(|id| !id.is_empty()) else {
            return Err("epg.upsertChannel needs a [channel_id].".to_owned());
        };
        let display_name = text(args, "display_name").unwrap_or(channel_id);
        let icon = text(args, "icon").filter(|icon| !icon.is_empty());
        let existing = db::table("epg_channels")
            .filter(col("epg_id").eq(epg.id))
            .filter(col("channel_id").eq(channel_id))
            .filter(col("user_id").eq(user))
            .value::<i64>("id")
            .await
            .map_err(failed)?;
        if self.dry_run {
            return Ok(json!({"id": existing, "dry_run": true}));
        }
        let now = laravel::now();
        let values = Values::new()
            .set("display_name", display_name)
            .set("icon", icon)
            .set("updated_at", now.clone());
        let id = match existing {
            Some(id) => {
                db::table("epg_channels")
                    .filter(col("id").eq(id))
                    .update(values)
                    .await
                    .map_err(failed)?;
                id
            }
            None => db::table("epg_channels")
                .insert_get_id(
                    values
                        .set("epg_id", epg.id)
                        .set("channel_id", channel_id)
                        .set("name", channel_id)
                        .set("user_id", user)
                        .set("created_at", now),
                    "id",
                )
                .await
                .map_err(failed)?,
        };
        Ok(json!({"id": id, "dry_run": false}))
    }

    /// Deletes a channel of the plugin's EPG.
    pub(super) async fn delete_epg_channel(&self, args: &Value) -> Answer {
        let Some(id) = int(args, "id") else {
            return Err("epg.deleteChannel needs the channel's [id].".to_owned());
        };
        self.owned_epg_channel(id).await?;
        // Kept while a channel other than the plugin's own maps to it (`removeEpgChannel()`)
        let user = self.user()?;
        let mapped = db::table("channels")
            .filter(col("epg_channel_id").eq(id))
            .filter(db::expr(db::raw!("coalesce(channels.info->>'plugin', '')")).ne(self.plugin_id.as_str()))
            .filter(col("user_id").eq(user))
            .exists()
            .await
            .map_err(failed)?;
        if mapped {
            return Ok(json!({"deleted": false, "dry_run": self.dry_run}));
        }
        if self.dry_run {
            return Ok(json!({"deleted": false, "dry_run": true}));
        }
        db::table("epg_channels")
            .filter(col("id").eq(id))
            .delete()
            .await
            .map_err(failed)?;
        Ok(json!({"deleted": true, "dry_run": false}))
    }

    /// Writes the plugin's EPG's XMLTV file, records its counts as synced, and rebuilds the guide's
    /// cache from it (`GenerateEpgCache`), as YouTubearr's PHP class did.
    pub(super) async fn write_xmltv(&self, args: &Value) -> Answer {
        let epg = self.require_own_epg().await?;
        let Some(xml) = text(args, "xml") else {
            return Err("epg.writeXmltv needs the [xml].".to_owned());
        };
        if xml.len() > super::host::MAX_FILE_BYTES {
            return Err("The XMLTV file is too large.".to_owned());
        }
        if self.dry_run {
            return Ok(json!({"written": false, "dry_run": true}));
        }
        let disk = laravel::storage::disk("local").map_err(failed)?;
        disk.put(&epg.file_path(), xml.as_bytes().to_vec())
            .await
            .map_err(failed)?;
        let channels = int(args, "channels").unwrap_or(0).max(0);
        let programmes = int(args, "programmes").unwrap_or(0).max(0);
        let now = laravel::now();
        db::table("epgs")
            .filter(col("id").eq(epg.id))
            .update(
                Values::new()
                    .set("channel_count", channels as i32)
                    .set("programme_count", programmes as i32)
                    .set("synced", now.clone())
                    .set("status", "completed")
                    .set("errors", Option::<String>::None)
                    .set("updated_at", now),
            )
            .await
            .map_err(failed)?;
        crate::jobs::StartEpgCache {
            uuid: epg.uuid.to_string(),
            notify: false,
        }
        .dispatch()
        .await
        .map_err(failed)?;
        Ok(json!({"written": true, "dry_run": false}))
    }

    /// Deletes the plugin's EPG as deleting any EPG does (its files, then the row, whose channels
    /// and programmes cascade).
    pub(super) async fn delete_epg(&self) -> Answer {
        let Some(epg) = self.own_epg().await? else {
            return Ok(json!({"deleted": false, "dry_run": self.dry_run}));
        };
        if self.dry_run {
            return Ok(json!({"deleted": false, "dry_run": true}));
        }
        crate::epg::actions::delete(&epg).await.map_err(failed)?;
        Ok(json!({"deleted": true, "dry_run": false}))
    }
}
