//! The model hooks the record tools' writes would skip. PHP's tools saved through Eloquent, so
//! a record's hooks ran; these write with the query builder, so each record kind with hooks is
//! saved the way its page saves it: the record loaded before the write and after it, then the
//! page's save, which writes the changed columns again and runs the hooks (playlists, EPGs,
//! merged and custom playlists and aliases), or the hooks' side effects of what changed.

use laravel::db::{self, col};
use laravel::time::Timestamp;
use serde_json::{Map, Value};

use crate::http::handlers::ui::playlists::aliases::{self, AliasRow};
use crate::http::handlers::ui::playlists::auths::form::username_taken;
use crate::http::handlers::ui::playlists::combined::{self, CombinedPlaylist, Kind};
use crate::http::handlers::ui::playlists::default_auth::breaks_stream_url;
use crate::models::{Epg, Group, Playlist, User};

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
