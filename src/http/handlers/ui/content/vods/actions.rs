//! The VOD list's bulk actions (`VodResource::getBulkActionSchema()`). They post to the Live
//! Channels' handlers (`channels::actions`), which tell a VOD selection from a live one; only
//! the VOD Metadata section and the delete are the VOD list's own.

use crate::media::tmdb::manual::Kind;
use crate::media::tmdb::selection;
use laravel::auth::Authenticated;
use laravel::prelude::*;

use super::PATH;
use crate::http::handlers::ui::content::add_to::{self, Item};
use crate::http::handlers::ui::content::channels::actions::{self as live, ids};
use crate::http::handlers::ui::content::find_replace;
use crate::http::handlers::ui::resource::list::{AfterDelete, Selected, Selection};
use crate::http::handlers::ui::resource::{Action, Field, Icon, Variant, toast};
use crate::jobs::{CacheNow, ProcessVodMetadata, QueueCachedContentDownloads, RunFollowUps};
use crate::media::cached_content_dispatch;
use crate::models::{Channel, Playlist, User};
use crate::playlist::follow_ups::{FollowUp, StrmScope, TmdbLookup};
use crate::proxy::stream_profile::StreamProfile;
use crate::support::lang;
use crate::support::settings::GeneralSettings;

/// The bulk actions, a menu per section (`BulkModalActionGroup::section()`).
pub(super) async fn bulk_actions(user: &User) -> laravel::Result<Vec<Action>> {
    let caching = crate::proxy::cached::is_enabled(&GeneralSettings::load().await?);
    let playlists: Vec<(String, String)> = Playlist::query()
        .filter(Playlist::user_id.eq(user.id))
        .get()
        .await?
        .into_iter()
        .map(|playlist| (playlist.id.to_string(), playlist.name))
        .collect();
    let url = |path: &str| format!("{PATH}/{path}");
    let playlist_and_groups = vec![
        add_to::custom_playlist_action(
            user,
            url("custom-playlist"),
            &url("custom-playlist-categories"),
            Item::Vod,
            true,
        )
        .await?,
        Action::post("move", "Move to Group", url("move"))
            .icon(Icon::ArrowLeftRight)
            .confirm(
                "Move to Group",
                Some("Move the selected VOD(s) to the chosen group."),
                "Move now",
            )
            .field(
                Field::select("playlist", "Playlist", playlists)
                    .sets_on_change(None, &[("group", serde_json::Value::Null)])
                    .help("Select a source - only VODs in the selected source will be moved. Any VODs selected from another source will be ignored."),
            )
            .field(
                Field::select("group", "Group", Vec::<(String, String)>::new())
                    .options_from(url("move-groups"), &["playlist"])
                    .help("Select the group you would like to move the items to."),
            )
            .rules_from::<live::MoveForm>(),
        Action::post("recount", "Renumber Channels", url("recount"))
            .icon(Icon::Hash)
            .confirm(
                "Renumber Channels",
                Some("Renumber the selected channels sequentially? Channel numbers will be assigned based on the current sort order."),
                "Confirm",
            )
            .field(
                Field::number("start", "Start Number", None, None)
                    .default("1"),
            )
            .rules_from::<live::RecountForm>(),
    ];
    let logo = vec![
        Action::post("preferred_logo", "Update preferred icon", url("preferred-logo"))
            .icon(Icon::Image)
            .confirm(
                "Update preferred icon",
                Some("Update the preferred icon for the selected channel(s)."),
                "Update now",
            )
            .field(
                Field::select(
                    "logo_type",
                    "Preferred Icon",
                    [("channel", "Channel"), ("epg", "EPG")].map(|(value, label)| (value.to_owned(), label.to_owned())),
                )
                .help("Prefer logo from channel or EPG."),
            )
            .rules_from::<live::LogoTypeForm>(),
        Action::post("set_logo_override_url", "Set logo override URL", url("logo-override"))
            .icon(Icon::Link)
            .confirm(
                "Set logo override URL",
                Some("Apply a single logo override URL to all selected VOD channels. Leave empty to remove overrides."),
                "Apply URL",
            )
            .field(
                Field::text("logo", "Logo override URL").asset_picker()
                    .help("Leave empty to remove the custom logo and use provider/EPG logo."),
            ),
        Action::post(
            "refresh_logo_cache",
            "Refresh logo cache (selected)",
            url("refresh-logo-cache"),
        )
        .icon(Icon::RefreshCw)
        .confirm(
            "Refresh logo cache (selected)",
            Some("Clear cached logos and poster images for selected VOD channels so they are fetched again on the next request."),
            "Refresh selected cache",
        ),
    ];
    let metadata = vec![
        Action::post("process_vod", "Fetch Provider Metadata", url("process-metadata-selected"))
            .icon(Icon::Download)
            .confirm(
                "Fetch Provider Metadata",
                Some("Fetch and process VOD metadata for the selected channels? Only enabled VOD channels will be processed."),
                "Yes, process now",
            )
            .field(Field::toggle("overwrite_existing", "Overwrite Existing Metadata").help(
                "Overwrite existing metadata? If disabled, it will only fetch and process metadata if it does not already exist.",
            )),
        Action::post("fetch_tmdb_ids", "Fetch TMDB Metadata", url("fetch-tmdb-selected"))
            .icon(Icon::Search)
            .confirm(
                "Fetch TMDB Metadata",
                Some("Search TMDB for matching movies and fetch full metadata (plot, artwork, cast, genres) plus TMDB and IMDB IDs for the selected VOD channels? This also enables Trash Guides compatibility for Radarr/Sonarr."),
                "Yes, fetch metadata now",
            )
            .field(Field::toggle("overwrite_existing", "Overwrite Existing Metadata").help(
                "Overwrite existing TMDB metadata? If disabled, only items missing metadata are fetched.",
            )),
        Action::post("sync", "Sync VOD .strm files", url("sync-strm-selected"))
            .icon(Icon::FileDown)
            .confirm(
                "Sync VOD .strm files",
                Some("Sync selected VOD .strm files now? This will generate .strm files for the selected VOD channels at the path set for the channels."),
                "Yes, sync now",
            ),
    ];
    let find_replace = vec![
        find_replace::bulk_action(
            user,
            "channels",
            &url("find-replace"),
            "Select what you would like to find and replace in the selected channels.",
            &[
                ("title", "Channel Title"),
                ("name", "Channel Name (tvg-name)"),
                ("info->description", "Description (metadata)"),
                ("info->genre", "Genre (metadata)"),
            ],
        )
        .await?,
        find_replace::bulk_reset_action(
            &url("find-replace-reset"),
            "Reset Find & Replace results back to playlist defaults for the selected channels. This will remove any custom values set in the selected column.",
            &[
                ("title", "Channel Title"),
                ("name", "Channel Name (tvg-name)"),
                ("logo", "Channel Logo (tvg-logo)"),
                ("url", "Custom URL (tvg-url)"),
            ],
        ),
    ];
    let streaming = vec![
        Action::post("set-stream-profile", "Set Stream Profile", url("stream-profile"))
            .icon(Icon::Settings)
            .confirm(
                "Set Stream Profile",
                Some("Assign (or clear) a stream profile for the selected channels."),
                "Apply",
            )
            .field(
                Field::select("stream_profile_id", "Stream Profile", StreamProfile::choices(user.id).await?)
                    .placeholder("None (clear profile)")
                    .help("The stored profile only takes effect when the channel (or its playlist) has proxy enabled."),
            )
            .field(
                Field::toggle("overwrite_existing", "Overwrite existing assignments")
                    .help("When off, only channels without a stream profile will be updated. When on, all selected channels will be overwritten (including clearing back to none)."),
            ),
        Action::post("enable-merge", "Enable Merge", url("enable-merge"))
            .icon(Icon::Shrink)
            .confirm(
                "Enable Merge",
                Some("Allow merging for selected channels when running \"Merge Same ID\" jobs."),
                "Enable now",
            ),
        Action::post("disable-merge", "Disable Merge", url("disable-merge"))
            .icon(Icon::Shrink)
            .variant(Variant::Outline)
            .confirm(
                "Disable Merge",
                Some("Don't allow merging for selected channels when running \"Merge Same ID\" jobs."),
                "Disable now",
            ),
        Action::post("failover", "Add as failover", url("failover"))
            .icon(Icon::Repeat)
            .confirm(
                "Add as failover",
                Some("Add the selected channel(s) to the chosen channel as failover sources."),
                "Add failovers now",
            )
            .field(
                Field::search_select(
                    "master_channel_id",
                    "Search for master channel",
                    url("failover-masters"),
                    &[],
                    Default::default(),
                )
                .single()
                .help("To use as the master for the selected channel."),
            )
            .rules_from::<live::FailoverForm>(),
    ];
    let probing = vec![
        Action::post("enable-probing", "Enable Probing", url("enable-probing"))
            .icon(Icon::Signal)
            .confirm(
                "Enable Probing",
                Some("Enable stream probing for the selected VOD streams. They will be included in stream probing jobs."),
                "Enable now",
            ),
        Action::post("disable-probing", "Disable Probing", url("disable-probing"))
            .icon(Icon::Signal)
            .variant(Variant::Outline)
            .confirm(
                "Disable Probing",
                Some("Disable stream probing for the selected VOD streams. They will be excluded from stream probing jobs."),
                "Disable now",
            ),
        Action::post("probe-streams", "Probe Streams", url("probe"))
            .icon(Icon::Signal)
            .confirm(
                "Probe Streams",
                Some("Probe the selected VOD streams with ffprobe to collect stream metadata (codec, resolution, bitrate, HDR). This data enables Trash Guide naming with stream-stat-based detection."),
                "Start probing",
            ),
    ];
    let enabling = vec![
        Action::post("enable", "Enable selected", url("enable"))
            .icon(Icon::CircleCheck)
            .confirm(
                "Enable selected",
                Some("Enable the selected channel(s) now?"),
                "Yes, enable now",
            ),
        Action::post("disable", "Disable selected", url("disable"))
            .icon(Icon::CircleX)
            .variant(Variant::Destructive)
            .confirm(
                "Disable selected",
                Some("Disable the selected channel(s) now?"),
                "Yes, disable now",
            ),
        Action::delete("delete", "Delete selected", PATH).confirm(
            "Delete selected",
            Some("Are you sure you want to delete the selected VOD channels? This action cannot be undone."),
            "Yes, delete VODs",
        ),
    ];
    Ok([
        Action::group("playlist_groups", "Playlist & Groups", playlist_and_groups),
        Action::group("logo", "Logo", logo),
        Action::group("metadata", "VOD Metadata", metadata),
        Action::group("find_replace", "Find & Replace", find_replace),
        Action::group("streaming", "Streaming", streaming),
        Action::group("probing", "Probing", probing),
    ]
    .into_iter()
    .chain(caching.then(|| {
        Action::group(
            "caching",
            "Caching",
            vec![
                Action::post("cache_now", "Cache Now", url("cache-now"))
                    .icon(Icon::Download)
                    .confirm(
                        "Cache selected VODs?",
                        Some("Queue background downloads of every selected VOD to local storage, or add them to Radarr if Radarr is set up for caching. VODs that are already cached, queued, or have no cacheable source URL are skipped."),
                        "Cache now",
                    ),
            ],
        )
    }))
    .chain([Action::group("enable_disable", "Enable / Disable", enabling)])
    .collect())
}

#[laravel::input]
#[validate(anyone)]
pub struct MetadataForm {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<Selection>,
    #[serde(default)]
    overwrite_existing: bool,
}

/// "Fetch Provider Metadata" on the selection (`ProcessVod`), when any of it is VOD.
pub async fn process_selected(
    user: Authenticated<User>,
    Valid(input): Valid<MetadataForm>,
) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    let count = Channel::query()
        .filter(Channel::id.is_in(ids.clone()))
        .filter(Channel::is_vod.eq(true))
        .count()
        .await?;
    if count > 0 {
        ProcessVodMetadata {
            channel_ids: Some(ids),
            playlist_id: None,
            force: input.overwrite_existing,
        }
        .dispatch()
        .await?;
    }
    toast(
        "success",
        &format!("Fetching VOD metadata for {count} channel(s)"),
        Some(&lang::get(
            "The VOD metadata fetching and processing has been started. You will be notified when it is complete.",
        )),
    )?;
    Ok(Redirect::back())
}

/// "Fetch TMDB Metadata" on the selection (`FetchTmdbMetadata`, scope `items`).
pub async fn fetch_tmdb_selected(
    user: Authenticated<User>,
    Valid(input): Valid<MetadataForm>,
) -> laravel::Result<Redirect> {
    if !crate::http::handlers::ui::content::tmdb::has_api_key().await? {
        return Ok(Redirect::back());
    }
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    let count = ids.len();
    if !ids.is_empty() {
        RunFollowUps {
            steps: vec![FollowUp::TmdbLookup(TmdbLookup {
                scope: crate::media::tmdb::scope::Scope {
                    vod_channel_ids: Some(ids.into_iter().map(Into::into).collect()),
                    ..Default::default()
                },
                overwrite_existing: input.overwrite_existing,
                user_id: Some(user.id),
                ..TmdbLookup::default()
            })],
        }
        .dispatch()
        .await?;
    }
    toast(
        "success",
        &format!("Fetching TMDB IDs for {count} VOD channel(s)"),
        Some(&lang::get(
            "The TMDB metadata fetch has been started. You will be notified when it is complete.",
        )),
    )?;
    Ok(Redirect::back())
}

/// "Sync VOD .strm files" on the selection (`SyncVodStrm`).
pub async fn sync_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    if !ids.is_empty() {
        RunFollowUps {
            steps: vec![FollowUp::VodStrm(StrmScope {
                ids: Some(ids),
                ..StrmScope::default()
            })],
        }
        .dispatch()
        .await?;
    }
    toast(
        "success",
        ".strm files are being synced for selected VOD channels",
        Some(&lang::get("You will be notified once complete.")),
    )?;
    Ok(Redirect::back())
}

/// The delete (`DeleteBulkAction`): each channel through the model's delete.
pub async fn destroy_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    crate::playlist::channels::delete(&ids).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// The row actions (`getTableActions()`): the actions menu, Edit and View. Play comes later.
pub(super) fn row_actions() -> Vec<Action> {
    let url = |path: &str| format!("{PATH}/{{key}}/{path}");
    vec![
        Action::group(
        "actions",
        "Actions",
        vec![
            Action::post("fetch_tmdb_ids", "Fetch TMDB Metadata", url("fetch-tmdb"))
                .icon(Icon::Film)
                .confirm(
                    "Fetch TMDB Metadata",
                    Some("Fetch full metadata (plot, artwork, cast, genres, episodes) plus TMDB, TVDB and IMDB IDs for this title from The Movie Database."),
                    "Fetch metadata now",
                )
                .field(Field::toggle("overwrite_existing", "Overwrite Existing Metadata").help(
                    "Overwrite existing TMDB metadata? If disabled, only items missing metadata are fetched.",
                )),
            super::super::tmdb::manual_search_action(url("manual-tmdb"), Kind::Movie),
            Action::post("process_vod", "Fetch Provider Metadata", url("process-metadata"))
                .icon(Icon::Download)
                .confirm(
                    "Fetch Provider Metadata",
                    Some("Fetch and process VOD metadata for the selected channel."),
                    "Yes, process now",
                )
                .field(Field::toggle("overwrite_existing", "Overwrite Existing Metadata").help(
                    "Overwrite existing metadata? If disabled, it will only fetch and process metadata if it does not already exist.",
                )),
            Action::post("sync", "Sync VOD .strm file", url("sync-strm"))
                .icon(Icon::FileDown)
                .confirm(
                    "Sync VOD .strm file",
                    Some("Sync VOD .strm files now? This will generate .strm files for this VOD channel at the path set for this channel."),
                    "Yes, sync now",
                ),
            Action::post("probe", "Probe Stream", url("probe"))
                .icon(Icon::Signal)
                .confirm(
                    "Probe Stream",
                    Some("Probe this VOD with ffprobe to collect stream metadata (codec, resolution, bitrate, HDR). This data enables Trash Guide naming with stream-stat-based detection."),
                    "Start probing",
                ),
            cache_now_action(""),
            Action::delete("delete", "Delete", format!("{PATH}/{{key}}")).confirm(
                "Delete",
                Some("Are you sure you want to delete this VOD channel? This action cannot be undone."),
                "Yes, delete VOD",
            ),
        ],
        ),
        Action::play("play", "Play", "/player/items/channel/{key}"),
        Action::visit("edit", "Edit", format!("{PATH}/{{key}}/edit"))
            .icon(Icon::Pencil)
            .icon_only()
            .slide_over(),
        Action::visit("view", "View", format!("{PATH}/{{key}}"))
            .icon(Icon::Eye)
            .icon_only(),
    ]
}

/// Cache Now on one VOD (`getCacheNowAction()`), its confirmation naming `title`.
pub(super) fn cache_now_action(title: &str) -> Action {
    Action::post("cache_now", "Cache Now", format!("{PATH}/{{key}}/cache-now"))
        .icon(Icon::Download)
        .confirm(
            "Cache this VOD?",
            Some(&lang::trans(
                "Dispatch a background job to download \":title\" to local storage for offline playback, or add it to Radarr if Radarr is set up for caching.",
                &[("title", &title)],
            )),
            "Cache now",
        )
}

/// The row actions a VOD offers: Probe Stream only while probing is on, and Cache Now only
/// while caching is on and the VOD can be cached.
pub(super) fn offered(channel: &Channel, caching: bool) -> Vec<&'static str> {
    let mut offered = vec!["fetch_tmdb_ids", "manual_tmdb_search", "process_vod", "sync"];
    if channel.probe_enabled {
        offered.push("probe");
    }
    if caching
        && cached_content_dispatch::can_cache_channel(
            channel.is_vod.unwrap_or(false),
            channel.playlist_id,
            channel.url_custom.as_deref(),
            channel.url.as_deref(),
        )
    {
        offered.push("cache_now");
    }
    offered.extend(["play", "delete", "edit", "view"]);
    offered
}

/// "Cache Now" on one VOD (`CacheNow`, queued): the user is told how it went.
/// "Manual TMDB Search"'s pick on one VOD (`ApplyTmdbMatch`): its TMDB and IMDB IDs and full
/// metadata.
pub async fn manual_tmdb(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<super::super::tmdb::Picked>,
) -> laravel::Result<Redirect> {
    let channel = super::find(&user, id).await?;
    let result = match super::super::tmdb::client().await? {
        Some(client) => {
            selection::apply_vod(
                &client,
                channel,
                input.tmdb_id,
                crate::http::handlers::ui::resource::list::fresh_timestamp().await?,
            )
            .await?
        }
        None => None,
    };
    super::super::tmdb::applied_toast(result, false)?;
    Ok(Redirect::back())
}

pub async fn cache_now(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let channel = super::find(&user, id).await?;
    CacheNow {
        kind: "vod".to_owned(),
        id: channel.id,
        user_id: user.id,
    }
    .dispatch()
    .await?;
    caching_started()
}

/// "Cache Now" on the selection (`QueueCacheDownloads`): queued in the background, which
/// sends one summary.
pub async fn cache_now_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    QueueCachedContentDownloads {
        kind: "vod".to_owned(),
        ids,
        user_id: user.id,
        seasons: None,
    }
    .dispatch()
    .await?;
    caching_started()
}

/// The toast a Cache Now leaves (`->after()`).
fn caching_started() -> laravel::Result<Redirect> {
    toast(
        "success",
        "Caching started",
        Some(&lang::get(
            "Cache downloads are being queued in the background. You will be notified once the process is complete.",
        )),
    )?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct OverwriteForm {
    #[serde(default)]
    overwrite_existing: bool,
}

/// "Fetch TMDB Metadata" on one VOD (`FetchTmdbMetadata`, scope `items`).
pub async fn fetch_tmdb(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<OverwriteForm>,
) -> laravel::Result<Redirect> {
    if !crate::http::handlers::ui::content::tmdb::has_api_key().await? {
        return Ok(Redirect::back());
    }
    let channel = super::find(&user, id).await?;
    RunFollowUps {
        steps: vec![FollowUp::TmdbLookup(TmdbLookup {
            scope: crate::media::tmdb::scope::Scope {
                vod_channel_ids: Some(vec![channel.id.into()]),
                ..Default::default()
            },
            overwrite_existing: input.overwrite_existing,
            user_id: Some(user.id),
            ..TmdbLookup::default()
        })],
    }
    .dispatch()
    .await?;
    toast(
        "success",
        "TMDB Search Started",
        Some(&lang::get(
            "Fetching metadata from TMDB. Check the logs or refresh the page in a few seconds.",
        )),
    )?;
    Ok(Redirect::back())
}

/// "Fetch Provider Metadata" on one VOD (`ProcessVod`).
pub async fn process(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<OverwriteForm>,
) -> laravel::Result<Redirect> {
    let channel = super::find(&user, id).await?;
    ProcessVodMetadata {
        channel_ids: Some(vec![channel.id]),
        playlist_id: None,
        force: input.overwrite_existing,
    }
    .dispatch()
    .await?;
    toast(
        "success",
        "Fetching VOD metadata for channel",
        Some(&lang::get(
            "The VOD metadata fetching and processing has been started. You will be notified when it is complete.",
        )),
    )?;
    Ok(Redirect::back())
}

/// "Sync VOD .strm file" on one VOD (`SyncVodStrm`).
pub async fn sync(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let channel = super::find(&user, id).await?;
    RunFollowUps {
        steps: vec![FollowUp::VodStrm(StrmScope {
            ids: Some(vec![channel.id]),
            ..StrmScope::default()
        })],
    }
    .dispatch()
    .await?;
    toast(
        "success",
        "VOD .strm file is being synced now",
        Some(&lang::get("You will be notified once complete.")),
    )?;
    Ok(Redirect::back())
}

/// "Probe Stream" on one VOD (`ProbeChannels`, `vod`).
pub async fn probe(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let channel = super::find(&user, id).await?;
    crate::http::handlers::ui::content::channels::actions::probe_vod(&user, vec![channel.id]).await?;
    toast(
        "success",
        "Stream probing started",
        Some(&lang::get("You will be notified once complete.")),
    )?;
    Ok(Redirect::back())
}

/// The delete (`DeleteAction`), through the model's delete; from the edit page, on to the list.
pub async fn destroy(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<AfterDelete>,
) -> laravel::Result<Redirect> {
    let channel = super::find(&user, id).await?;
    crate::playlist::channels::delete(&[channel.id]).await?;
    toast("success", "Deleted", None)?;
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to(PATH),
        _ => Redirect::back(),
    })
}
