//! The VOD groups' metadata actions (`VodGroupResource`): Fetch Provider Metadata, Fetch TMDB
//! Metadata, Reclassify to TMDB Genres and Sync VOD .strm file, for a group or the selected.

use laravel::auth::Authenticated;
use laravel::prelude::*;

use super::{Kind, find, selected};
use crate::http::handlers::ui::content::tmdb;
use crate::http::handlers::ui::resource::{Action, Field, Icon, toast};
use crate::jobs::{ProcessVodMetadata, RunFollowUps};
use crate::models::{Channel, Group, User};
use crate::playlist::follow_ups::{FollowUp, StrmScope};
use crate::support::lang;

const RECLASSIFY_ONE: &str = "Reclassify this playlist's VOD groups to TMDB genres now? Channels in non-genre-matching groups will be moved to Uncategorized. Groups protected by an Auto-Add to Custom Playlist rule are skipped.";
const RECLASSIFY_SELECTED: &str = "Reclassify the selected playlists' VOD groups to TMDB genres now? Channels in non-genre-matching groups will be moved to Uncategorized. Groups protected by an Auto-Add to Custom Playlist rule are skipped.";

fn process_action(url: String, description: &str) -> Action {
    Action::post("process_vod", "Fetch Provider Metadata", url)
        .icon(Icon::Download)
        .confirm("Fetch Provider Metadata", Some(description), "Yes, process now")
        .field(
            Field::toggle("overwrite_existing", "Overwrite Existing Metadata").help(
                "Overwrite existing metadata? If disabled, it will only fetch and process metadata if it does not already exist.",
            ),
        )
}

fn sync_action(url: String, description: &str) -> Action {
    Action::post("sync_vod", "Sync VOD .strm file", url)
        .icon(Icon::FileDown)
        .confirm("Sync VOD .strm file", Some(description), "Yes, sync now")
}

/// The row menu's VOD actions, after the sorts.
pub(super) fn row_actions() -> Vec<Action> {
    let path = Kind::Vod.path();
    vec![
        process_action(
            format!("{path}/{{key}}/process-metadata"),
            "Fetch and process VOD metadata for the group channels.",
        ),
        tmdb::fetch_action(format!("{path}/{{key}}/fetch-tmdb"), tmdb::Kind::Vod),
        tmdb::reclassify_action(format!("{path}/{{key}}/reclassify"), RECLASSIFY_ONE),
        sync_action(
            format!("{path}/{{key}}/sync-strm"),
            "Sync group VOD channels .strm files now? This will generate .strm files for the group channels.",
        ),
    ]
}

/// The bulk VOD actions, after Sort by Release Date.
pub(super) fn bulk_actions() -> Vec<Action> {
    let path = Kind::Vod.path();
    vec![
        tmdb::reclassify_action(format!("{path}/reclassify"), RECLASSIFY_SELECTED),
        process_action(
            format!("{path}/process-metadata"),
            "Fetch and process VOD metadata for the selected group channels.",
        ),
        tmdb::fetch_action(format!("{path}/fetch-tmdb"), tmdb::Kind::Vod),
        sync_action(
            format!("{path}/sync-strm"),
            "Sync selected group VOD channels .strm files now? This will generate .strm files for the group channels.",
        ),
    ]
}

/// What the VOD actions post: the selection, for the bulk ones, and the overwrite toggle.
#[laravel::input]
#[validate(anyone)]
pub struct VodForm {
    #[serde(default)]
    keys: Vec<String>,
    #[serde(default)]
    overwrite_existing: bool,
}

/// The group, or the selected groups.
async fn groups(user: &User, id: Option<i64>, keys: &[String]) -> laravel::Result<Vec<Group>> {
    Ok(match id {
        Some(id) => vec![find(user, Kind::Vod, id).await?],
        None => selected(user, Kind::Vod, keys).await?,
    })
}

/// The groups' enabled channels, by id (`enabled_channels()->orderBy('id')`).
async fn enabled_channels(groups: &[Group], vod_only: bool) -> laravel::Result<Vec<i64>> {
    if groups.is_empty() {
        return Ok(Vec::new());
    }
    let mut channels = Channel::query()
        .filter(Channel::is_aio_failover_clone.eq(false))
        .filter(Channel::group_id.is_in(groups.iter().map(|group| group.id)))
        .filter(Channel::enabled.eq(true));
    if vod_only {
        channels = channels.filter(Channel::is_vod.eq(true));
    }
    channels.order_by(Channel::id.asc()).pluck(Channel::id).await
}

/// "Fetch Provider Metadata" (`ProcessVod`): the groups' enabled VOD channels fetched again.
async fn process(user: &User, id: Option<i64>, input: &VodForm) -> laravel::Result<Redirect> {
    let groups = groups(user, id, &input.keys).await?;
    let ids = enabled_channels(&groups, true).await?;
    if !ids.is_empty() {
        ProcessVodMetadata {
            channel_ids: Some(ids),
            playlist_id: None,
            force: input.overwrite_existing,
        }
        .dispatch()
        .await?;
    }
    let (title, body) = if id.is_some() {
        (
            "Fetching VOD metadata for channel",
            "The VOD metadata fetching and processing has been started for the group channels. Only enabled channels will be processed. You will be notified when it is complete.",
        )
    } else {
        (
            "Fetching VOD metadata for selected group channels",
            "The VOD metadata fetching and processing has been started for the selected group channels. Only enabled channels will be processed. You will be notified when it is complete.",
        )
    };
    toast("success", title, Some(&lang::get(body)))?;
    Ok(Redirect::back())
}

pub async fn process_one(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<VodForm>,
) -> laravel::Result<Redirect> {
    process(&user, Some(id), &input).await
}

pub async fn process_selected(user: Authenticated<User>, Valid(input): Valid<VodForm>) -> laravel::Result<Redirect> {
    process(&user, None, &input).await
}

/// "Fetch TMDB Metadata" for the groups.
async fn fetch_tmdb(user: &User, id: Option<i64>, input: &VodForm) -> laravel::Result<Redirect> {
    let groups = groups(user, id, &input.keys).await?;
    let ids = groups.iter().map(|group| group.id).collect();
    tmdb::fetch(user, ids, tmdb::Kind::Vod, input.overwrite_existing).await?;
    Ok(Redirect::back())
}

pub async fn fetch_tmdb_one(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<VodForm>,
) -> laravel::Result<Redirect> {
    fetch_tmdb(&user, Some(id), &input).await
}

pub async fn fetch_tmdb_selected(user: Authenticated<User>, Valid(input): Valid<VodForm>) -> laravel::Result<Redirect> {
    fetch_tmdb(&user, None, &input).await
}

/// "Reclassify to TMDB Genres": the groups' playlists, each once.
async fn reclassify(user: &User, id: Option<i64>, input: &VodForm) -> laravel::Result<Redirect> {
    let groups = groups(user, id, &input.keys).await?;
    let playlists = groups.iter().filter_map(|group| group.playlist_id).collect();
    tmdb::reclassify(user, playlists, tmdb::Kind::Vod).await?;
    Ok(Redirect::back())
}

pub async fn reclassify_one(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<VodForm>,
) -> laravel::Result<Redirect> {
    reclassify(&user, Some(id), &input).await
}

pub async fn reclassify_selected(user: Authenticated<User>, Valid(input): Valid<VodForm>) -> laravel::Result<Redirect> {
    reclassify(&user, None, &input).await
}

/// "Sync VOD .strm file" (`SyncVodStrm`): the groups' enabled channels' files written.
async fn sync_strm(user: &User, id: Option<i64>, input: &VodForm) -> laravel::Result<Redirect> {
    let groups = groups(user, id, &input.keys).await?;
    let ids = enabled_channels(&groups, false).await?;
    if !ids.is_empty() {
        RunFollowUps {
            steps: vec![FollowUp::VodStrm(StrmScope {
                ids: Some(ids),
                notify: true,
                ..StrmScope::default()
            })],
        }
        .dispatch()
        .await?;
    }
    let title = if id.is_some() {
        ".strm files are being synced for the group channels. Only enabled channels will be synced."
    } else {
        ".strm files are being synced for the selected group channels. Only enabled channels will be synced."
    };
    toast(
        "success",
        title,
        Some(&lang::get("You will be notified once complete.")),
    )?;
    Ok(Redirect::back())
}

pub async fn sync_strm_one(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<VodForm>,
) -> laravel::Result<Redirect> {
    sync_strm(&user, Some(id), &input).await
}

pub async fn sync_strm_selected(user: Authenticated<User>, Valid(input): Valid<VodForm>) -> laravel::Result<Redirect> {
    sync_strm(&user, None, &input).await
}
