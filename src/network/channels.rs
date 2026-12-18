//! `NetworkChannelSyncService`: a network projected into a real channel and group on its network
//! playlist, so merged playlists, the M3U and Xtream output and channel counts see it without
//! special cases (issue #1303).

use laravel::db::{self, Values, col};
use laravel::time::Timestamp;

use crate::support::app_time;
use crate::support::settings::GeneralSettings;

/// `PROJECTED_ATTRIBUTES`: a save that changes none of these leaves the projection alone.
pub const PROJECTED_ATTRIBUTES: &[&str] = &[
    "name",
    "logo",
    "channel_number",
    "enabled",
    "group_name",
    "network_playlist_id",
];

/// The network's columns its channel is built from.
#[derive(db::FromRow)]
struct Projected {
    id: i64,
    uuid: Option<String>,
    name: String,
    logo: Option<String>,
    channel_number: Option<i32>,
    enabled: bool,
    group_name: Option<String>,
    network_playlist_id: Option<i64>,
}

/// The channel row `updateOrCreate()` compares against.
#[derive(db::FromRow, PartialEq)]
struct ChannelRow {
    id: i64,
    user_id: i64,
    name: Option<String>,
    title: Option<String>,
    url: Option<String>,
    logo: Option<String>,
    group: Option<String>,
    group_id: Option<i64>,
    group_internal: Option<String>,
    channel: Option<i32>,
    enabled: bool,
    is_vod: bool,
    stream_id: Option<String>,
    source_id: Option<String>,
}

/// `syncNetwork()`: the network's channels dropped from playlists it no longer outputs to, its
/// channel upserted on the one it does, and the groups the change left empty pruned.
pub async fn sync_network(network_id: i64, now: Timestamp) -> laravel::Result<()> {
    let Some(network) = db::table("networks")
        .filter(col("id").eq(network_id))
        .select([
            "id",
            "uuid",
            "name",
            "logo",
            "channel_number",
            "enabled",
            "group_name",
            "network_playlist_id",
        ])
        .first::<Projected>()
        .await?
    else {
        return Ok(());
    };
    let mut affected = remove_channels(network.id, network.network_playlist_id).await?;
    if let Some(playlist_id) = network.network_playlist_id {
        let owner: Option<i64> = db::table("playlists")
            .filter(col("id").eq(playlist_id))
            .value("user_id")
            .await?;
        if let Some(user_id) = owner {
            upsert_channel(playlist_id, user_id, &network, now).await?;
            affected.push(playlist_id);
        }
    }
    prune_empty_groups(affected).await
}

/// `removeNetwork()`: the network's projection removed everywhere, pruning groups left empty.
pub async fn remove_network(network_id: i64) -> laravel::Result<()> {
    let affected = remove_channels(network_id, None).await?;
    prune_empty_groups(affected).await
}

/// `upsertChannel()`: the network's group found or made on the playlist, then its channel.
async fn upsert_channel(playlist_id: i64, user_id: i64, network: &Projected, now: Timestamp) -> laravel::Result<()> {
    // `effective_group_name`
    let group_name = network
        .group_name
        .clone()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Networks".to_owned());
    // `Group::firstOrCreate()`, which skips trashed groups
    let found: Option<i64> = db::table("groups")
        .filter(col("playlist_id").eq(playlist_id) & col("name").eq(group_name.as_str()) & col("deleted_at").is_null())
        .order_by(col("id").asc())
        .value("id")
        .await?;
    let group_id = match found {
        Some(id) => id,
        None => {
            db::table("groups")
                .insert_get_id(
                    Values::new()
                        .set("playlist_id", playlist_id)
                        .set("name", group_name.as_str())
                        .set("user_id", user_id)
                        .set("name_internal", group_name.as_str())
                        .set("enabled", true)
                        .set("created_at", now)
                        .set("updated_at", now),
                    "id",
                )
                .await?
        }
    };
    // The fixed HLS endpoint on the configured base URL: unlike the `stream_url` accessor it
    // doesn't follow the broadcast state, and the endpoint starts on-demand broadcasts itself
    let settings = GeneralSettings::load().await?;
    let uuid = network.uuid.clone().unwrap_or_default();
    let url = crate::xtream::library::get_base_url(&settings, &format!("/network/{uuid}/live.m3u8"));
    let key = format!("network-{}", network.id);
    let wanted = |id: i64| ChannelRow {
        id,
        user_id,
        name: Some(network.name.clone()),
        title: Some(network.name.clone()),
        url: Some(url.clone()),
        logo: network.logo.clone(),
        group: Some(group_name.clone()),
        group_id: Some(group_id),
        group_internal: Some(group_name.clone()),
        channel: network.channel_number,
        enabled: network.enabled,
        is_vod: false,
        stream_id: Some(key.clone()),
        source_id: Some(key.clone()),
    };
    let values = |row: &ChannelRow| {
        Values::new()
            .set("user_id", row.user_id)
            .set("name", row.name.clone())
            .set("title", row.title.clone())
            .set("url", row.url.clone())
            .set("logo", row.logo.clone())
            .set("group", row.group.clone())
            .set("group_id", row.group_id)
            .set("group_internal", row.group_internal.clone())
            .set("channel", row.channel)
            .set("enabled", row.enabled)
            .set("is_vod", row.is_vod)
            .set("stream_id", row.stream_id.clone())
            .set("source_id", row.source_id.clone())
    };
    let existing = db::table("channels")
        .filter(col("playlist_id").eq(playlist_id) & col("network_id").eq(network.id))
        .order_by(col("id").asc())
        .first::<ChannelRow>()
        .await?;
    match existing {
        Some(current) => {
            let wanted = wanted(current.id);
            // Eloquent saves (and touches) only a changed row
            if wanted != current {
                db::table("channels")
                    .filter(col("id").eq(current.id))
                    .update(values(&wanted).set("updated_at", now))
                    .await?;
            }
        }
        None => {
            // `ChannelObserver::creating()`: the group's stream profile
            let profile: Option<i64> = db::table("groups")
                .filter(col("id").eq(group_id))
                .value::<Option<i64>>("stream_profile_id")
                .await?
                .flatten();
            db::table("channels")
                .insert(
                    values(&wanted(0))
                        .set("playlist_id", playlist_id)
                        .set("network_id", network.id)
                        .set("stream_profile_id", profile)
                        .set("uuid", crate::support::strings::ordered_uuid(app_time::instant()))
                        .set("created_at", now)
                        .set("updated_at", now),
                )
                .await?;
        }
    }
    Ok(())
}

/// `removeChannels()`: the network's channels deleted (but the ones on `except`), returning the
/// playlists they were on.
async fn remove_channels(network_id: i64, except: Option<i64>) -> laravel::Result<Vec<i64>> {
    let mut condition = col("network_id").eq(network_id);
    if let Some(except) = except {
        condition &= col("playlist_id").ne(except);
    }
    let playlists: Vec<i64> = db::table("channels")
        .filter(condition.clone())
        .distinct()
        .pluck("playlist_id")
        .await?;
    if !playlists.is_empty() {
        db::table("channels").filter(condition).delete().await?;
    }
    Ok(playlists)
}

/// `pruneEmptyGroups()`: the network playlists' groups left without channels, removed outright
/// (they hold no user data, and a soft delete would pile up a row per rename).
async fn prune_empty_groups(mut playlist_ids: Vec<i64>) -> laravel::Result<()> {
    if playlist_ids.is_empty() {
        return Ok(());
    }
    playlist_ids.sort_unstable();
    playlist_ids.dedup();
    let network_playlists = db::table("playlists")
        .filter(col("id").is_in(playlist_ids) & col("is_network_playlist").eq(true))
        .select(["id"]);
    db::table("groups")
        .filter(
            col("playlist_id").is_in(network_playlists)
                & col("custom").eq(false)
                & !db::exists(db::table("channels").filter(col("channels.group_id").eq(col("groups.id")))),
        )
        .delete()
        .await?;
    Ok(())
}
