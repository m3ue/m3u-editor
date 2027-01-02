//! Action tools that invoke the editor's own helpers and background jobs (custom playlist item
//! management, playlist sync/reset/duplicate/metadata, and EPG process/cache/reset). Each action
//! waits for the user's approval before running.

use futures_util::future::BoxFuture;
use laravel::db::{self, col};
use serde_json::{Value, json};

use crate::copilot::{Context, Tool, integer, integers, schema, string};
use crate::custom_playlist::items::Request as CustomPlaylistRequest;
use crate::epg::actions as epg_actions;
use crate::jobs::{AddGroupsToCustomPlaylist, AddItemsToCustomPlaylist, DetachItemsFromCustomPlaylist};
use crate::models::{Epg, Playlist};
use crate::playlist::actions::{self as playlist_actions, Processing};
use crate::support::app_time;

pub(super) struct CustomPlaylistItems;

impl Tool for CustomPlaylistItems {
    fn name(&self) -> &'static str {
        "custom_playlist_items"
    }

    fn label(&self) -> &'static str {
        "Update custom playlist items"
    }

    fn description(&self, _: &Context) -> String {
        "List items inside a custom playlist (list_items, read-only), or add items, add whole groups/categories, or detach items using the editor's background jobs (requires approval). Call list_items first before detaching so you only detach IDs actually attached to that playlist.".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({
                "action": {
                    "type": "string",
                    "enum": ["list_items", "add_items", "add_groups", "detach"],
                    "description": "What to do: list_items (show items currently in the playlist, no approval), add_items (channel/VOD/series IDs), add_groups (group/category IDs), or detach (remove attached item IDs)."
                },
                "custom_playlist_id": {
                    "type": "integer",
                    "description": "The custom playlist's ID."
                },
                "ids": {
                    "type": "array",
                    "items": {"type": "integer"},
                    "description": "The item or group/category IDs to add or detach."
                },
                "item_type": {
                    "type": "string",
                    "enum": ["channel", "vod", "series"],
                    "description": "Item kind (default: channel)."
                },
                "mode": {
                    "type": "string",
                    "enum": ["original", "select", "create"],
                    "description": "Group/category mode for adds (default: original)."
                },
                "category": {
                    "type": "string",
                    "description": "Existing or new group/category name when mode is select or create."
                }
            }),
            &["action", "custom_playlist_id"],
        )
    }

    fn approval(&self, arguments: &Value) -> Option<String> {
        let action = string(arguments, "action").unwrap_or_else(|| "modify".to_owned());
        if action == "list_items" {
            return None;
        }
        let id = integer(arguments, "custom_playlist_id").unwrap_or_default();
        let count = integers(arguments, "ids").len();
        let item_type = string(arguments, "item_type").unwrap_or_else(|| "channel".to_owned());
        Some(match action.as_str() {
            "add_items" => format!("Add {count} {item_type} item(s) to Custom Playlist #{id}."),
            "add_groups" => {
                let kind = if item_type == "series" {
                    "category(ies)"
                } else {
                    "group(s)"
                };
                format!("Add {count} {item_type} {kind} to Custom Playlist #{id}.")
            }
            "detach" => format!("Detach {count} {item_type} item(s) from Custom Playlist #{id}."),
            _ => format!("Run '{action}' on Custom Playlist #{id}."),
        })
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            let playlist_id = integer(&arguments, "custom_playlist_id").unwrap_or_default();
            let exists = db::table("custom_playlists")
                .filter(col("id").eq(playlist_id) & col("user_id").eq(context.user.id))
                .exists()
                .await?;
            if !exists {
                return Ok(format!("Custom Playlist #{playlist_id} not found."));
            }
            let action = string(&arguments, "action").unwrap_or_default();
            let item_type = string(&arguments, "item_type").unwrap_or_else(|| "channel".to_owned());
            let r#type = match item_type.as_str() {
                "channel" | "vod" | "series" => item_type,
                other => return Ok(format!("Unknown item_type '{other}'. Use channel, vod, or series.")),
            };
            let (pivot, fk, items_table) = if r#type == "series" {
                ("series_custom_playlist", "series_id", "series")
            } else {
                ("channel_custom_playlist", "channel_id", "channels")
            };
            if action == "list_items" {
                let total = db::table(pivot)
                    .filter(col("custom_playlist_id").eq(playlist_id))
                    .count()
                    .await?;
                if total == 0 {
                    return Ok(format!(
                        "Custom Playlist #{playlist_id} has no {item_kind} items attached.",
                        item_kind = r#type
                    ));
                }
                let join_left = format!("{items_table}.id");
                let join_right = format!("{pivot}.{fk}");
                let select_id = format!("{items_table}.id");
                let select_name = format!("{items_table}.name");
                let filter_col = format!("{pivot}.custom_playlist_id");
                let rows: Vec<(i64, Option<String>)> = db::table(pivot)
                    .join(items_table, col(join_left.as_str()).eq(col(join_right.as_str())))
                    .filter(col(filter_col.as_str()).eq(playlist_id))
                    .select([select_id.as_str(), select_name.as_str()])
                    .order_by(col(select_id.as_str()).asc())
                    .limit(50)
                    .get()
                    .await?;
                let mut lines = vec![format!(
                    "Custom Playlist #{playlist_id} has {total} {item_kind} item(s) (showing {}):",
                    rows.len(),
                    item_kind = r#type
                )];
                for (id, name) in rows {
                    let label = name.unwrap_or_else(|| "(unnamed)".to_owned());
                    lines.push(format!("- #{id}: {label}"));
                }
                return Ok(lines.join("\n"));
            }
            let ids = integers(&arguments, "ids");
            if ids.is_empty() {
                return Ok("No valid IDs were provided.".to_owned());
            }
            if action == "detach" {
                let attached: Vec<(i64,)> = db::table(pivot)
                    .select([fk])
                    .filter(col("custom_playlist_id").eq(playlist_id) & col(fk).is_in(ids.clone()))
                    .limit(200)
                    .get()
                    .await?;
                let attached_ids: Vec<i64> = attached.into_iter().map(|(id,)| id).collect();
                if attached_ids.is_empty() {
                    return Ok(format!(
                        "None of those IDs are attached to Custom Playlist #{playlist_id}. Call custom_playlist_items with action 'list_items' first to see its actual items."
                    ));
                }
                let count = attached_ids.len();
                let request = CustomPlaylistRequest {
                    user_id: context.user.id,
                    custom_playlist_id: playlist_id,
                    ids: attached_ids,
                    data: json!({}),
                    r#type,
                };
                DetachItemsFromCustomPlaylist { request }.dispatch().await?;
                return Ok(format!(
                    "Queued detaching {count} attached item(s) from Custom Playlist #{playlist_id}."
                ));
            }
            let owned_table = match action.as_str() {
                "add_items" => items_table,
                "add_groups" => {
                    if r#type == "series" {
                        "categories"
                    } else {
                        "groups"
                    }
                }
                other => {
                    return Ok(format!(
                        "Unknown action '{other}'. Use list_items, add_items, add_groups, or detach."
                    ));
                }
            };
            let owned_ids: Vec<i64> = db::table(owned_table)
                .filter(col("id").is_in(ids.clone()) & col("user_id").eq(context.user.id))
                .pluck("id")
                .await?;
            let skipped: Vec<String> = ids
                .iter()
                .filter(|id| !owned_ids.contains(id))
                .map(ToString::to_string)
                .collect();
            if owned_ids.is_empty() {
                let noun = if action == "add_groups" {
                    "groups/categories"
                } else {
                    "items"
                };
                return Ok(format!(
                    "None of those {noun} belong to your library. Nothing was queued."
                ));
            }
            let count = owned_ids.len();
            let skipped_note = if skipped.is_empty() {
                String::new()
            } else {
                format!(
                    " Left out {} ID(s) not in your library: {}.",
                    skipped.len(),
                    skipped.join(", ")
                )
            };
            let mode = string(&arguments, "mode").unwrap_or_else(|| "original".to_owned());
            let mut data = json!({ "mode": mode });
            if let Some(category) = string(&arguments, "category") {
                match mode.as_str() {
                    "select" => data["category"] = json!(category),
                    "create" => data["new_category"] = json!(category),
                    _ => {}
                }
            }
            let request = CustomPlaylistRequest {
                user_id: context.user.id,
                custom_playlist_id: playlist_id,
                ids: owned_ids,
                data,
                r#type,
            };
            match action.as_str() {
                "add_items" => {
                    AddItemsToCustomPlaylist { request }.dispatch().await?;
                    Ok(format!(
                        "Queued adding {count} item(s) to Custom Playlist #{playlist_id}.{skipped_note}"
                    ))
                }
                "add_groups" => {
                    AddGroupsToCustomPlaylist { request }.dispatch().await?;
                    Ok(format!(
                        "Queued adding {count} group(s)/category(ies) to Custom Playlist #{playlist_id}.{skipped_note}"
                    ))
                }
                _ => unreachable!(),
            }
        })
    }
}

pub(super) struct PlaylistAction;

impl Tool for PlaylistAction {
    fn name(&self) -> &'static str {
        "playlist_action"
    }

    fn label(&self) -> &'static str {
        "Run playlist action"
    }

    fn description(&self, _: &Context) -> String {
        "Run a playlist action using the editor's own helpers: process (sync & import), reset (stop a running sync and set its status back to pending; does not delete anything), duplicate, fetch_vod_metadata, or fetch_series_metadata. The user approves it before it runs.".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({
                "id": {"type": "integer", "description": "The source playlist's ID."},
                "action": {
                    "type": "string",
                    "enum": ["process", "reset", "duplicate", "fetch_vod_metadata", "fetch_series_metadata"],
                    "description": "The action to run. 'reset' stops a running sync and sets the status back to pending without deleting anything."
                },
                "name": {"type": "string", "description": "Name for the copy (required for duplicate)."},
                "overwrite": {"type": "boolean", "description": "Overwrite existing metadata (default: false)."}
            }),
            &["id", "action"],
        )
    }

    fn approval(&self, arguments: &Value) -> Option<String> {
        let action = string(arguments, "action").unwrap_or_else(|| "run".to_owned());
        let id = integer(arguments, "id").unwrap_or_default();
        Some(match action.as_str() {
            "process" => format!("Sync and import Playlist #{id}."),
            "reset" => format!(
                "Stop any running sync for Playlist #{id} and set its status back to pending (does not delete anything)."
            ),
            "duplicate" => match string(arguments, "name") {
                Some(name) => format!("Duplicate Playlist #{id} as '{name}'."),
                None => format!("Duplicate Playlist #{id}."),
            },
            "fetch_vod_metadata" => {
                if arguments["overwrite"].as_bool().unwrap_or(false) {
                    format!("Fetch and overwrite VOD metadata for Playlist #{id}.")
                } else {
                    format!("Fetch VOD metadata for Playlist #{id}.")
                }
            }
            "fetch_series_metadata" => {
                if arguments["overwrite"].as_bool().unwrap_or(false) {
                    format!("Fetch and overwrite series metadata for Playlist #{id}.")
                } else {
                    format!("Fetch series metadata for Playlist #{id}.")
                }
            }
            _ => format!("Run '{action}' on Playlist #{id}."),
        })
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            let id = integer(&arguments, "id").unwrap_or_default();
            let Some(playlist) = Playlist::query()
                .filter(Playlist::id.eq(id) & Playlist::user_id.eq(context.user.id))
                .first()
                .await?
            else {
                return Ok(format!("Playlist #{id} not found."));
            };
            let now = app_time::to_second(app_time::now(&context.settings.timezone()));
            let action = string(&arguments, "action").unwrap_or_default();
            let overwrite = arguments["overwrite"].as_bool().unwrap_or(false);
            match action.as_str() {
                "process" => match playlist_actions::process(&playlist, now).await? {
                    Processing::Import => Ok(format!("Queued sync and import for Playlist #{id}.")),
                    Processing::MediaServer => Ok(format!("Queued media server sync for Playlist #{id}.")),
                },
                "reset" => {
                    playlist_actions::reset(&playlist, now).await?;
                    Ok(format!(
                        "Stopped any running sync for Playlist #{id} and set its status back to pending (nothing was deleted)."
                    ))
                }
                "duplicate" => {
                    let Some(name) = string(&arguments, "name") else {
                        return Ok("Provide a 'name' for the duplicated playlist.".to_owned());
                    };
                    playlist_actions::duplicate(&playlist, name.clone()).await?;
                    Ok(format!("Queued duplicating Playlist #{id} as '{name}'."))
                }
                "fetch_vod_metadata" => {
                    playlist_actions::fetch_metadata(&playlist, false, overwrite, now).await?;
                    Ok(format!("Queued VOD metadata fetch for Playlist #{id}."))
                }
                "fetch_series_metadata" => {
                    playlist_actions::fetch_metadata(&playlist, true, overwrite, now).await?;
                    Ok(format!("Queued series metadata fetch for Playlist #{id}."))
                }
                other => Ok(format!(
                    "Unknown action '{other}'. Use process, reset, duplicate, fetch_vod_metadata, or fetch_series_metadata."
                )),
            }
        })
    }
}

pub(super) struct EpgAction;

impl Tool for EpgAction {
    fn name(&self) -> &'static str {
        "epg_action"
    }

    fn label(&self) -> &'static str {
        "Run EPG action"
    }

    fn description(&self, _: &Context) -> String {
        "Run an EPG action using the editor's own helpers: process (sync & import), cache, or reset (stop a running sync and set its status back to pending; does not delete anything). The user approves it before it runs.".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({
                "id": {"type": "integer", "description": "The EPG's ID."},
                "action": {
                    "type": "string",
                    "enum": ["process", "cache", "reset"],
                    "description": "The action to run. 'reset' stops a running sync and sets the status back to pending without deleting anything."
                }
            }),
            &["id", "action"],
        )
    }

    fn approval(&self, arguments: &Value) -> Option<String> {
        let action = string(arguments, "action").unwrap_or_else(|| "run".to_owned());
        let id = integer(arguments, "id").unwrap_or_default();
        Some(match action.as_str() {
            "process" => format!("Sync and import EPG #{id}."),
            "cache" => format!("Rebuild the cache for EPG #{id}."),
            "reset" => format!(
                "Stop any running sync for EPG #{id} and set its status back to pending (does not delete anything)."
            ),
            _ => format!("Run '{action}' on EPG #{id}."),
        })
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            let id = integer(&arguments, "id").unwrap_or_default();
            let Some(epg) = Epg::query()
                .filter(Epg::id.eq(id) & Epg::user_id.eq(context.user.id))
                .first()
                .await?
            else {
                return Ok(format!("EPG #{id} not found."));
            };
            let now = app_time::to_second(app_time::now(&context.settings.timezone()));
            let action = string(&arguments, "action").unwrap_or_default();
            match action.as_str() {
                "process" => {
                    epg_actions::process(&epg, now).await?;
                    Ok(format!("Queued sync and import for EPG #{id}."))
                }
                "cache" => {
                    epg_actions::cache(&epg, now).await?;
                    Ok(format!("Queued EPG cache build for EPG #{id}."))
                }
                "reset" => {
                    epg_actions::reset(&epg, now).await?;
                    Ok(format!(
                        "Stopped any running sync for EPG #{id} and set its status back to pending (nothing was deleted)."
                    ))
                }
                other => Ok(format!("Unknown action '{other}'. Use process, cache, or reset.")),
            }
        })
    }
}
