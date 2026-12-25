//! The user's other records a plugin's settings may pick (`manifest::SELECTABLE_MODELS`), as
//! read-only lists of listed columns.

use laravel::db::{self, col};
use serde_json::{Value, json};

use super::host::{Answer, Host};
use crate::models::{Epg, Group};

/// The most groups one `groups.list` call answers.
const MAX_GROUPS: i64 = 5000;

impl Host {
    pub(super) async fn list_custom_playlists(&self) -> Answer {
        self.combined_playlists("custom_playlists").await
    }

    pub(super) async fn list_merged_playlists(&self) -> Answer {
        self.combined_playlists("merged_playlists").await
    }

    async fn combined_playlists(&self, table: &str) -> Answer {
        let user = self.user()?;
        let playlists: Vec<(i64, String, String)> = db::table(table)
            .filter(col("user_id").eq(user))
            .order_by("name")
            .order_by("id")
            .select(["id", "name", "uuid"])
            .get()
            .await
            .map_err(|error| error.to_string())?;
        Ok(playlists
            .into_iter()
            .map(|(id, name, uuid)| json!({"id": id, "name": name, "uuid": uuid}))
            .collect())
    }

    pub(super) async fn list_groups(&self, args: &Value) -> Answer {
        let playlist_id = args["playlist_id"]
            .as_i64()
            .ok_or("groups.list needs a [playlist_id].")?;
        self.owned_playlist(playlist_id).await?;
        let mut query = Group::query().filter(Group::playlist_id.eq(playlist_id) & Group::deleted_at.is_null());
        if let Some(is_vod) = args["is_vod"].as_bool() {
            query = query.filter(if is_vod {
                Group::kind.eq("vod")
            } else {
                Group::kind.is_distinct_from("vod")
            });
        }
        if let Some(after) = args["after_id"].as_i64() {
            query = query.filter(Group::id.gt(after));
        }
        let limit = args["limit"].as_i64().unwrap_or(MAX_GROUPS).clamp(1, MAX_GROUPS);
        let groups = query
            .order_by(Group::id.asc())
            .limit(limit as u64)
            .get()
            .await
            .map_err(|error| error.to_string())?;
        Ok(groups
            .into_iter()
            .map(|group| {
                json!({
                    "id": group.id,
                    "playlist_id": group.playlist_id,
                    "name": group.name,
                    "name_internal": group.name_internal,
                    "is_vod": group.kind.as_deref() == Some("vod"),
                    "enabled": group.enabled,
                    "custom": group.custom,
                    "is_merged": group.is_merged,
                    "parent_id": group.parent_id,
                    "sort_order": group.sort_order,
                })
            })
            .collect())
    }

    pub(super) async fn list_stream_profiles(&self) -> Answer {
        let user = self.user()?;
        let profiles: Vec<(i64, String, Option<String>, String, String)> = db::table("stream_profiles")
            .filter(col("user_id").eq(user))
            .order_by("name")
            .order_by("id")
            .select(["id", "name", "description", "format", "backend"])
            .get()
            .await
            .map_err(|error| error.to_string())?;
        Ok(profiles
            .into_iter()
            .map(|(id, name, description, format, backend)| {
                json!({"id": id, "name": name, "description": description, "format": format, "backend": backend})
            })
            .collect())
    }

    pub(super) async fn list_guides(&self) -> Answer {
        let user = self.user()?;
        let guides = Epg::query()
            .filter(Epg::user_id.eq(user))
            .order_by(Epg::name.asc())
            .order_by(Epg::id.asc())
            .get()
            .await
            .map_err(|error| error.to_string())?;
        Ok(guides.iter().map(super::guides::summary).collect())
    }
}
