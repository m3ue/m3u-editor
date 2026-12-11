//! The VOD list's bulk actions (`VodResource::getBulkActionSchema()`). They post to the Live
//! Channels' handlers (`channels::actions`), which tell a VOD selection from a live one; only
//! the VOD Metadata section and the delete are the VOD list's own.

use laravel::auth::Authenticated;
use laravel::prelude::*;

use super::PATH;
use crate::http::handlers::ui::content::add_to::{self, Item};
use crate::http::handlers::ui::content::channels::actions::ids;
use crate::http::handlers::ui::content::find_replace;
use crate::http::handlers::ui::resource::list::Selected;
use crate::http::handlers::ui::resource::{Action, Field, Icon, Variant, toast};
use crate::jobs::{ProcessVodMetadata, RunFollowUps};
use crate::models::{Channel, Playlist, User};
use crate::playlist::follow_ups::{FollowUp, StrmScope, TmdbLookup};
use crate::proxy::stream_profile::StreamProfile;
use crate::support::lang;

/// The bulk actions, a menu per section (`BulkModalActionGroup::section()`).
pub(super) async fn bulk_actions(user: &User) -> laravel::Result<Vec<Action>> {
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
                    .required()
                    .sets_on_change(None, &[("group", serde_json::Value::Null)])
                    .help("Select a playlist - only VODs in the selected playlist will be moved. Any VODs selected from another playlist will be ignored."),
            )
            .field(
                Field::select("group", "Group", Vec::<(String, String)>::new())
                    .required()
                    .options_from(url("move-groups"), &["playlist"])
                    .help("Select the group you would like to move the items to."),
            ),
        Action::post("recount", "Renumber Channels", url("recount"))
            .icon(Icon::Hash)
            .confirm(
                "Renumber Channels",
                Some("Renumber the selected channels sequentially? Channel numbers will be assigned based on the current sort order."),
                "Confirm",
            )
            .field(
                Field::number("start", "Start Number", None, None)
                    .required()
                    .default("1"),
            ),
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
                .required()
                .help("Prefer logo from channel or EPG."),
            ),
        Action::post("set_logo_override_url", "Set logo override URL", url("logo-override"))
            .icon(Icon::Link)
            .confirm(
                "Set logo override URL",
                Some("Apply a single logo override URL to all selected VOD channels. Leave empty to remove overrides."),
                "Apply URL",
            )
            .field(
                Field::text("logo", "Logo override URL")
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
                .required()
                .help("To use as the master for the selected channel."),
            ),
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
    Ok(vec![
        Action::group("playlist_groups", "Playlist & Groups", playlist_and_groups),
        Action::group("logo", "Logo", logo),
        Action::group("metadata", "VOD Metadata", metadata),
        Action::group("find_replace", "Find & Replace", find_replace),
        Action::group("streaming", "Streaming", streaming),
        Action::group("probing", "Probing", probing),
        Action::group("enable_disable", "Enable / Disable", enabling),
    ])
}

#[laravel::input]
#[validate(anyone)]
pub struct MetadataForm {
    #[validate(required)]
    keys: Vec<String>,
    #[serde(default)]
    overwrite_existing: bool,
}

/// "Fetch Provider Metadata" on the selection (`ProcessVod`), when any of it is VOD.
pub async fn process_selected(
    user: Authenticated<User>,
    Valid(input): Valid<MetadataForm>,
) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys).await?;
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
    let ids = ids(&user, &input.keys).await?;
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
    let ids = ids(&user, &input.keys).await?;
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
    let ids = ids(&user, &input.keys).await?;
    crate::playlist::channels::delete(&ids).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
