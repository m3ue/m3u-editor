//! The model hooks the record tools' writes would skip. PHP's tools saved through Eloquent, so
//! a record's hooks ran; these write with the query builder, so each record kind with hooks is
//! saved the way its page saves it: the record loaded before the write and after it, then the
//! page's save, which writes the changed columns again and runs the hooks (playlists, EPGs,
//! merged and custom playlists and aliases), or the hooks' side effects of what changed.

use laravel::db::{self, col};
use laravel::time::Timestamp;
use serde_json::{Map, Value};

use crate::http::handlers::ui::networks;
use crate::http::handlers::ui::playlists::aliases::{self, AliasRow};
use crate::http::handlers::ui::playlists::auths::form::username_taken;
use crate::http::handlers::ui::playlists::combined::{self, CombinedPlaylist, Kind};
use crate::http::handlers::ui::playlists::default_auth::breaks_stream_url;
use crate::models::{Epg, Group, Playlist, PlaylistViewer, User};
use crate::support::strings;

/// A record as its page loads it, before a write.
pub(super) enum Before {
    Playlist(Box<Playlist>),
    Epg(Box<Epg>),
    Combined(Kind, Box<CombinedPlaylist>),
    Alias(Box<AliasRow>),
    /// Any other record, as the tools read it.
    Row(Map<String, Value>),
}

/// The record before a write to it.
pub(super) async fn before(table: &str, user: &User, id: i64, row: Map<String, Value>) -> laravel::Result<Before> {
    Ok(match table {
        "playlists" => match Playlist::query().filter(Playlist::id.eq(id)).first().await? {
            Some(playlist) => Before::Playlist(Box::new(playlist)),
            None => Before::Row(row),
        },
        "epgs" => match Epg::query().filter(Epg::id.eq(id)).first().await? {
            Some(epg) => Before::Epg(Box::new(epg)),
            None => Before::Row(row),
        },
        "custom_playlists" => Before::Combined(Kind::Custom, Box::new(combined::find(Kind::Custom, user, id).await?)),
        "merged_playlists" => Before::Combined(Kind::Merged, Box::new(combined::find(Kind::Merged, user, id).await?)),
        "playlist_aliases" => Before::Alias(Box::new(aliases::find(user, id).await?)),
        _ => Before::Row(row),
    })
}

/// Why a write may not happen, as the model's `saving` hooks refuse it, or for a login as its
/// form does. `id` is the record's, or 0 for a new one.
pub(super) async fn refused(
    table: &str,
    id: i64,
    fields: &[(String, Option<String>)],
) -> laravel::Result<Option<String>> {
    // `ChannelObserver::saving()`: a merged group only passes its children's channels through
    if table == "channels"
        && let Some((_, Some(group))) = fields.iter().find(|(column, _)| column == "group_id")
        && let Ok(group) = group.parse::<i64>()
        && db::table("groups")
            .filter(col("id").eq(group) & col("is_merged").eq(true))
            .exists()
            .await?
    {
        return Ok(Some(
            "Channels cannot be assigned to a merged group; assign them to one of its child groups instead.".to_owned(),
        ));
    }
    if table == "playlist_auths" {
        for (column, value) in fields {
            if !matches!(column.as_str(), "username" | "password") {
                continue;
            }
            let value = value.as_deref().unwrap_or_default();
            if value.is_empty() || breaks_stream_url(value) {
                return Ok(Some(format!(
                    "The {column} can't be empty or contain spaces or the characters / \\ ? # % because it is embedded in stream URLs."
                )));
            }
            if column == "username" && username_taken(value, id).await? {
                return Ok(Some(format!("The username '{value}' has already been taken.")));
            }
        }
    }
    Ok(None)
}

/// The hooks of a write to `table`'s record `id`, given it `before` and `after` it.
pub(super) async fn updated(
    table: &str,
    user: &User,
    id: i64,
    before: Before,
    after: &Map<String, Value>,
    now: Timestamp,
) -> laravel::Result<()> {
    match before {
        Before::Playlist(before) => {
            if let Some(after) = Playlist::query().filter(Playlist::id.eq(id)).first().await? {
                crate::playlist::actions::save(&before, &after, None, now).await?;
            }
        }
        Before::Epg(before) => {
            if let Some(after) = Epg::query().filter(Epg::id.eq(id)).first().await? {
                crate::epg::actions::update(&before, &after, now).await?;
            }
        }
        Before::Combined(kind, before) => {
            let after = combined::find(kind, user, id).await?;
            combined::save(kind, &before, &after, &crate::playlist::short_urls::app_url(), now).await?;
        }
        Before::Alias(before) => {
            let after = aliases::find(user, id).await?;
            aliases::form::save(&before, &after, &crate::playlist::short_urls::app_url(), now).await?;
        }
        Before::Row(before) => row_updated(table, id, &before, after, now).await?,
    }
    Ok(())
}

async fn row_updated(
    table: &str,
    id: i64,
    before: &Map<String, Value>,
    after: &Map<String, Value>,
    now: Timestamp,
) -> laravel::Result<()> {
    let changed = |column: &str| before.get(column) != after.get(column);
    match table {
        "channels" => {
            // `Channel::updated`: the guides with its programmes
            if changed("epg_channel_id") || changed("aed_profile_id") {
                crate::playlist::output::epg::clear_cache_for_channel_ids(&[id]).await?;
            }
            // `ChannelObserver::updated()`
            if changed("enabled") {
                crate::jobs::SyncPlexDvr::queue_if_configured(None, "channel_observer").await?;
            }
        }
        "groups" => {
            if let Some(group) = Group::query().filter(Group::id.eq(id)).first().await? {
                let changes = crate::playlist::groups::Changes {
                    name: changed("name").then(|| group.name.clone()),
                    aed_profile: changed("aed_profile_id"),
                };
                crate::playlist::groups::updated(&group, changes, now).await?;
            }
        }
        // `Network::updated`: its channel follows what it's built from
        "networks" => {
            if crate::network::channels::PROJECTED_ATTRIBUTES
                .iter()
                .any(|column| changed(column))
            {
                crate::network::channels::sync_network(id, now).await?;
            }
        }
        // `PlaylistAuth::saved`: its devices pick up their new settings profile
        "playlist_auths" => {
            if changed("tv_client_profile_id") {
                crate::tv_notifications::notify_playlist_auth_changed(id).await?;
            }
        }
        // `AedProfile::updated`: the cached guides with its programmes (#1930)
        "aed_profiles" => crate::playlist::output::epg::clear_cache_for_aed_profile(id).await?,
        _ => {}
    }
    Ok(())
}

/// Set generated or default values the model's `creating` hook fills in, before inserting.
pub(super) fn before_create(table: &str, fields: &mut Vec<(String, Option<String>)>, now: Timestamp) {
    let set_default = |fields: &mut Vec<(String, Option<String>)>, key: &str, val: String| {
        if let Some((_, existing)) = fields.iter_mut().find(|(col, _)| col == key) {
            if existing.as_deref().is_none_or(|s| s.trim().is_empty()) {
                *existing = Some(val);
            }
        } else {
            fields.push((key.to_owned(), Some(val)));
        }
    };

    match table {
        "custom_playlists" | "merged_playlists" => {
            set_default(fields, "uuid", strings::ordered_uuid(now));
        }
        "playlist_aliases" => {
            set_default(fields, "uuid", strings::ordered_uuid(now));
            fields.retain(|(col, _)| col != "short_urls");
        }
        "playlists" => {
            set_default(fields, "uuid", strings::ordered_uuid(now));
            set_default(
                fields,
                "sync_interval",
                crate::playlist::actions::DEFAULT_SYNC_INTERVAL.to_owned(),
            );
            if let Some((_, Some(raw))) = fields.iter_mut().find(|(col, _)| col == "xtream_config")
                && let Ok(mut config) = serde_json::from_str::<Value>(raw)
            {
                crate::playlist::actions::trim_xtream_url(&mut config);
                if let Ok(updated) = serde_json::to_string(&config) {
                    *raw = updated;
                }
            }
        }
        "epgs" => {
            set_default(fields, "uuid", strings::ordered_uuid(now));
            set_default(
                fields,
                "sync_interval",
                crate::epg::actions::DEFAULT_SYNC_INTERVAL.to_owned(),
            );
        }
        _ => {}
    }
}

/// Run the model's `created` hooks after inserting a row in `table`.
pub(super) async fn created(table: &str, id: i64, now: Timestamp) -> laravel::Result<()> {
    match table {
        "custom_playlists" => PlaylistViewer::create_admin("custom_playlist", id, now).await?,
        "merged_playlists" => PlaylistViewer::create_admin("merged_playlist", id, now).await?,
        "playlist_aliases" => PlaylistViewer::create_admin("alias", id, now).await?,
        "playlists" => crate::playlist::actions::created(id, now).await?,
        "epgs" => crate::epg::actions::created(id).await?,
        "networks" => crate::network::channels::sync_network(id, now).await?,
        _ => {}
    }
    Ok(())
}

/// Delete a record through the app's own delete helper when one exists. Returns `Ok(true)` if
/// deletion was handled (including deleting the row), or `Ok(false)` to fall through to the
/// generic query-builder delete.
pub(super) async fn delete(table: &str, user: &User, id: i64) -> laravel::Result<bool> {
    match table {
        "custom_playlists" => {
            let playlist = combined::find(Kind::Custom, user, id).await?;
            combined::delete(Kind::Custom, &playlist).await?;
            Ok(true)
        }
        "merged_playlists" => {
            let playlist = combined::find(Kind::Merged, user, id).await?;
            combined::delete(Kind::Merged, &playlist).await?;
            Ok(true)
        }
        "playlist_aliases" => {
            let alias = aliases::find(user, id).await?;
            aliases::delete(&alias).await?;
            Ok(true)
        }
        "playlists" => {
            if let Some(playlist) = Playlist::query().find(id).await? {
                crate::playlist::actions::delete(&playlist).await?;
            }
            Ok(true)
        }
        "epgs" => {
            if let Some(epg) = Epg::query().find(id).await? {
                crate::epg::actions::delete(&epg).await?;
            }
            Ok(true)
        }
        "networks" => {
            let network = networks::find(user, id).await?;
            networks::delete(&network).await?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use laravel::time::Timestamp;

    use super::before_create;

    #[test]
    fn before_create_fills_uuid_and_playlist_defaults() {
        let mut fields = vec![
            ("name".to_owned(), Some("My Source".to_owned())),
            (
                "xtream_config".to_owned(),
                Some(r#"{"url":"https://example.com/"}"#.to_owned()),
            ),
        ];
        before_create("playlists", &mut fields, Timestamp::UNIX_EPOCH);
        assert!(fields.iter().any(|(k, v)| k == "uuid" && v.is_some()));
        let interval = fields
            .iter()
            .find(|(k, _)| k == "sync_interval")
            .and_then(|(_, v)| v.as_deref());
        assert_eq!(interval, Some(crate::playlist::actions::DEFAULT_SYNC_INTERVAL));
        let xtream = fields
            .iter()
            .find(|(k, _)| k == "xtream_config")
            .and_then(|(_, v)| v.as_deref())
            .unwrap();
        assert_eq!(xtream, r#"{"url":"https://example.com"}"#);
    }

    #[test]
    fn before_create_alias_sets_uuid_and_drops_short_urls() {
        let mut fields = vec![
            ("name".to_owned(), Some("Alias".to_owned())),
            ("short_urls".to_owned(), Some("{}".to_owned())),
        ];
        before_create("playlist_aliases", &mut fields, Timestamp::UNIX_EPOCH);
        assert!(fields.iter().any(|(k, v)| k == "uuid" && v.is_some()));
        assert!(fields.iter().all(|(k, _)| k != "short_urls"));
    }

    #[test]
    fn before_create_epg_uses_default_sync_interval() {
        let mut fields = vec![("name".to_owned(), Some("Guide".to_owned()))];
        before_create("epgs", &mut fields, Timestamp::UNIX_EPOCH);
        let interval = fields
            .iter()
            .find(|(k, _)| k == "sync_interval")
            .and_then(|(_, v)| v.as_deref());
        assert_eq!(interval, Some(crate::epg::actions::DEFAULT_SYNC_INTERVAL));
        assert!(fields.iter().any(|(k, v)| k == "uuid" && v.is_some()));
    }
}
