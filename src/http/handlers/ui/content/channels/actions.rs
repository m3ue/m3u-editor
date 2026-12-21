//! The Channels table's bulk actions (`getTableBulkActions()`), in its modal's sections: playlist
//! and groups, logo, EPG, Find & Replace, streaming, probing, and enable and disable.

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel_http::validation::ValidAll;
use serde_json::json;

use super::PATH;
use crate::http::handlers::ui::content::add_to::{self, CategoriesQuery, CustomPlaylistForm, Item};
use crate::http::handlers::ui::content::find_replace;
use crate::http::handlers::ui::epg::maps::{self as epg_maps, MapEpg, MapSettings};
use crate::http::handlers::ui::resource::list::{Selected, Selection, fresh_timestamp};
use crate::http::handlers::ui::resource::{Action, Choice, Field, Icon, Variant, toast};
use crate::jobs::{ProbeLiveStreams, ProbeVodStreams};
use crate::models::{AedProfile, Channel, Group, Playlist, User};
use crate::playlist::channels::{self as bulk, Update};
use crate::playlist::stream_probe::{LiveOptions, VodOptions};
use crate::proxy::stream_profile::StreamProfile;
use crate::support::{lang, settings::GeneralSettings};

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
            Item::Channel,
            true,
        )
        .await?,
        Action::post("move", "Move to Group", url("move"))
            .icon(Icon::ArrowLeftRight)
            .confirm(
                "Move to Group",
                Some("Move the selected channel(s) to the chosen group."),
                "Move now",
            )
            .field(
                Field::select("playlist", "Playlist", playlists)
                    .sets_on_change(None, &[("group", serde_json::Value::Null)])
                    .help("Select a source - only channels in the selected source will be moved. Any channels selected from another source will be ignored."),
            )
            .field(
                Field::select("group", "Group", Vec::<(String, String)>::new())
                    .options_from(url("move-groups"), &["playlist"])
                    .help("Select the group you would like to move the items to."),
            )
            .rules_from::<MoveForm>(),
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
            .rules_from::<RecountForm>(),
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
            .rules_from::<LogoTypeForm>(),
        Action::post("set_logo_override_url", "Set logo override URL", url("logo-override"))
            .icon(Icon::Link)
            .confirm(
                "Set logo override URL",
                Some("Apply a single logo override URL to all selected channels. Leave empty to remove overrides."),
                "Apply URL",
            )
            .field(
                Field::text("logo", "Logo override URL")
                    .asset_picker()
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
            Some("Clear cached logos for selected channels so they are fetched again on the next request."),
            "Refresh selected cache",
        ),
    ];
    let epg = vec![
        epg_maps::map_selected_action(user, url("map")).await?,
        Action::post("unmap", "Undo EPG Map", url("unmap"))
            .icon(Icon::Undo2)
            .variant(Variant::Outline)
            .confirm(
                "Undo EPG Map",
                Some("Clear EPG mappings for the selected channels."),
                "Reset now",
            ),
        Action::post("enable-epg-mapping", "Enable EPG mapping", url("enable-epg-mapping"))
            .icon(Icon::CalendarDays)
            .confirm(
                "Enable EPG mapping",
                Some("Allow mapping EPG to selected channels when running EPG mapping jobs."),
                "Enable now",
            ),
        Action::post("disable-epg-mapping", "Disable EPG mapping", url("disable-epg-mapping"))
            .icon(Icon::CalendarDays)
            .variant(Variant::Outline)
            .confirm(
                "Disable EPG mapping",
                Some("Don't map EPG to selected channels when running EPG mapping jobs."),
                "Disable now",
            ),
        Action::post("set-aed-profile", "Set AED Profile", url("aed-profile"))
            .icon(Icon::Cpu)
            .confirm(
                "Set AED Profile",
                Some("Assign an AED profile to the selected channels for smart dummy EPG generation."),
                "Assign profile",
            )
            .field(
                Field::select("aed_profile_id", "AED Profile", AedProfile::choices(user.id).await?)
                    .help("Assign an AED profile to generate smart dummy EPG from channel titles."),
            )
            .rules_from::<AedForm>(),
        Action::post("remove-aed-profile", "Remove AED Profile", url("remove-aed-profile"))
            .icon(Icon::Cpu)
            .variant(Variant::Outline)
            .confirm(
                "Remove AED Profile",
                Some("Remove the AED profile from the selected channels. They will revert to standard dummy EPG."),
                "Remove profile",
            ),
        Action::post("set-timeshift", "Set Timeshift", url("timeshift"))
            .icon(Icon::Clock)
            .confirm(
                "Set Timeshift",
                Some("Set the timeshift value for the selected channels. Use 0 to disable catch-up."),
                "Set timeshift",
            )
            .field(
                Field::number("shift", "Timeshift value", Some(0), None)
                    .default("0")
                    .help("Set the timeshift (in hours) for the selected channels. Use 0 to disable catch-up."),
            )
            .rules_from::<ShiftForm>(),
        Action::post("set-epg-shift", "Set EPG shift", url("epg-shift"))
            .icon(Icon::Clock)
            .confirm(
                "Set EPG shift",
                Some("Set the EPG time shift (tvg-shift) for the selected channels. This shifts the EPG program schedule by the specified number of hours."),
                "Set EPG shift",
            )
            .field(
                Field::number("tvg_shift", "EPG Shift value", None, None)
                    .default("0")
                    .help("Shift the EPG time for the selected channels by this many hours. Use values like -2, -1, 0, 1, 2, etc. Use 0 to reset."),
            )
            .rules_from::<EpgShiftForm>(),
        Action::post("set-tvg-id", "Set TVG ID", url("tvg-id"))
            .icon(Icon::IdCard)
            .confirm(
                "Set TVG ID",
                Some("Set (or clear) the tvg-id override for the selected channels."),
                "Apply",
            )
            .field(
                Field::text("stream_id_custom", "TVG ID")
                    .help("Leave empty to clear the override and use the provider tvg-id again."),
            ),
    ];
    let columns = [("title", "Channel Title"), ("name", "Channel Name (tvg-name)")];
    let find_replace = vec![
        find_replace::bulk_action(
            user,
            "channels",
            &url("find-replace"),
            "Select what you would like to find and replace in the selected channels.",
            &columns,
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
        Action::post("set-tvg-type", "Set TVG Type", url("tvg-type"))
            .icon(Icon::Tag)
            .confirm(
                "Set TVG Type",
                Some("Set (or clear) the stream type for the selected channels. It is sent as the Xtream API stream_type, and as tvg-type in M3U playlists with \"Enable TVG Type Output\" turned on."),
                "Apply",
            )
            .field(
                Field::text("tvg_type", "TVG Type")
                    .placeholder("live, created_live, radio_streams, movies, tvshows")
                    .help("Leave empty to clear the override and use the provider type again."),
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
            .rules_from::<FailoverForm>(),
    ];
    let probing = vec![
        Action::post("enable-probing", "Enable Probing", url("enable-probing"))
            .icon(Icon::Signal)
            .confirm(
                "Enable Probing",
                Some("Enable stream probing for the selected channels. They will be included in stream probing jobs."),
                "Enable now",
            ),
        Action::post("disable-probing", "Disable Probing", url("disable-probing"))
            .icon(Icon::Signal)
            .variant(Variant::Outline)
            .confirm(
                "Disable Probing",
                Some("Disable stream probing for the selected channels. They will be excluded from stream probing jobs."),
                "Disable now",
            ),
        Action::post("probe-streams", "Probe Streams", url("probe"))
            .icon(Icon::Signal)
            .confirm(
                "Probe Streams",
                Some("Probe the selected channels with ffprobe to collect stream metadata (codec, resolution, bitrate). This data enables fast channel switching in Emby."),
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
    ];
    Ok(vec![
        Action::group("playlist_groups", "Playlist & Groups", playlist_and_groups),
        Action::group("logo", "Logo", logo),
        Action::group("epg", "EPG", epg),
        Action::group("find_replace", "Find & Replace", find_replace),
        Action::group("streaming", "Streaming", streaming),
        Action::group("probing", "Probing", probing),
        Action::group("enable_disable", "Enable / Disable", enabling),
    ])
}

/// The user's selected channels, by id (`PlaylistService::selectedRecordIds()`). The Live
/// Channels and VOD lists share these actions, each selecting from its own kind.
pub(in crate::http::handlers::ui::content) async fn ids(
    user: &User,
    keys: &[String],
    selection: Option<&Selection>,
) -> laravel::Result<Vec<i64>> {
    // Select all: every row of the table's query (`selection::channel_ids`)
    if let Some(selection) = selection {
        return super::super::selection::channel_ids(user, selection).await;
    }
    let keys: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    bulk::query()
        .filter(Channel::user_id.eq(user.id))
        .filter(Channel::id.is_in(keys))
        .order_by(Channel::id.asc())
        .pluck(Channel::id)
        .await
}

/// Whether the selection is the VOD list's: one list's rows, so its first row's.
async fn vod(ids: &[i64]) -> laravel::Result<bool> {
    let Some(first) = ids.first() else {
        return Ok(false);
    };
    Channel::query()
        .filter(Channel::id.eq(*first))
        .filter(Channel::is_vod.eq(true))
        .exists()
        .await
}

/// `updateSelected()`: one column set on the selection, then the action's toast.
async fn update(user: &User, keys: &[String], selection: Option<&Selection>, update: Update) -> laravel::Result<u64> {
    let ids = ids(user, keys, selection).await?;
    let vod = vod(&ids).await?;
    bulk::update(&ids, update, vod, fresh_timestamp().await?).await
}

fn done(title: &str, body: &str) -> laravel::Result<Redirect> {
    toast("success", title, Some(&lang::get(body)))?;
    Ok(Redirect::back())
}

/// ":count channel updated|:count channels updated".
fn updated(title: &str, count: u64) -> laravel::Result<Redirect> {
    let body = lang::choice(
        ":count channel updated|:count channels updated",
        count as i64,
        &[("count", &count)],
    );
    toast("success", title, Some(&body))?;
    Ok(Redirect::back())
}

pub async fn custom_playlist(
    user: Authenticated<User>,
    Valid(input): Valid<CustomPlaylistForm>,
) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    let item = if vod(&ids).await? { Item::Vod } else { Item::Channel };
    add_to::add_items_to_custom_playlist(&user, &input, ids, item).await
}

pub async fn custom_playlist_categories(
    user: Authenticated<User>,
    Query(query): Query<CategoriesQuery>,
) -> laravel::Result<Json<Vec<Choice>>> {
    Ok(Json(add_to::categories(&user, &query, Item::Channel).await?))
}

pub async fn vod_custom_playlist_categories(
    user: Authenticated<User>,
    Query(query): Query<CategoriesQuery>,
) -> laravel::Result<Json<Vec<Choice>>> {
    Ok(Json(add_to::categories(&user, &query, Item::Vod).await?))
}

#[laravel::query]
pub struct MoveGroupsQuery {
    playlist: Option<String>,
}

/// The playlist's live groups a channel can move to (`assignableTarget()`, named ones).
pub async fn move_groups(
    user: Authenticated<User>,
    Query(query): Query<MoveGroupsQuery>,
) -> laravel::Result<Json<Vec<Choice>>> {
    groups_of_kind(&user, &query, "live").await
}

/// The playlist's VOD groups a VOD can move to.
pub async fn vod_move_groups(
    user: Authenticated<User>,
    Query(query): Query<MoveGroupsQuery>,
) -> laravel::Result<Json<Vec<Choice>>> {
    groups_of_kind(&user, &query, "vod").await
}

async fn groups_of_kind(user: &User, query: &MoveGroupsQuery, kind: &str) -> laravel::Result<Json<Vec<Choice>>> {
    let Some(playlist_id) = query.playlist.as_deref().and_then(|id| id.parse::<i64>().ok()) else {
        return Ok(Json(Vec::new()));
    };
    let groups = Group::query()
        .filter(Group::user_id.eq(user.id))
        .filter(Group::playlist_id.eq(playlist_id))
        .filter(Group::kind.eq(kind))
        .filter(Group::is_merged.eq(false))
        .filter(Group::deleted_at.is_null())
        .filter(Group::name.is_not_null())
        .get()
        .await?;
    Ok(Json(
        groups
            .iter()
            .map(|group| Choice::new(&group.id.to_string(), group.name.as_deref().unwrap_or_default()))
            .collect(),
    ))
}

#[laravel::input]
#[validate(anyone)]
pub struct MoveForm {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<Selection>,
    #[validate(required, label = "Playlist")]
    playlist: Option<String>,
    #[validate(required, label = "Group")]
    group: Option<String>,
}

/// "Move to Group" (`MoveChannels`): the selection's channels on the playlist join the group.
pub async fn move_selected(user: Authenticated<User>, Valid(input): Valid<MoveForm>) -> laravel::Result<Redirect> {
    let parse = |value: &Option<String>| value.as_deref().and_then(|id| id.parse::<i64>().ok());
    let playlist_id = parse(&input.playlist).ok_or_else(|| laravel::abort(404))?;
    let group = Group::query()
        .filter(Group::id.eq(parse(&input.group).unwrap_or_default()))
        .filter(Group::user_id.eq(user.id))
        .filter(Group::deleted_at.is_null())
        .filter(Group::is_merged.eq(false))
        .first()
        .await?
        .or_abort(404)?;
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    crate::playlist::groups::move_channels(&ids, playlist_id, &group, fresh_timestamp().await?).await?;
    if vod(&ids).await? {
        return done(
            "VODs moved to group",
            "The selected VODs have been moved to the chosen group.",
        );
    }
    done(
        "Channels moved to group",
        "The selected channels have been moved to the chosen group.",
    )
}

#[laravel::input]
#[validate(anyone)]
pub struct RecountForm {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<Selection>,
    #[validate(required, label = "Start Number")]
    start: Option<i64>,
}

/// "Renumber Channels" (`RecountChannels`).
pub async fn recount(user: Authenticated<User>, Valid(input): Valid<RecountForm>) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    bulk::recount(&ids, input.start.unwrap_or(1), vod(&ids).await?).await?;
    done("Channels Renumbered", "The selected channels have been renumbered.")
}

#[laravel::input]
#[validate(anyone)]
pub struct LogoTypeForm {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<Selection>,
    #[validate(required, one_of(["channel", "epg"]), label = "Preferred Icon")]
    logo_type: Option<String>,
}

pub async fn preferred_logo(user: Authenticated<User>, Valid(input): Valid<LogoTypeForm>) -> laravel::Result<Redirect> {
    update(
        &user,
        &input.keys,
        input.selection.as_ref(),
        Update::LogoType(input.logo_type.unwrap_or_default()),
    )
    .await?;
    done("Preferred icon updated", "The preferred icon has been updated.")
}

#[laravel::input]
#[validate(anyone)]
pub struct LogoForm {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<Selection>,
    #[validate(url, label = "Logo override URL")]
    logo: Option<String>,
}

pub async fn logo_override(user: Authenticated<User>, Valid(input): Valid<LogoForm>) -> laravel::Result<Redirect> {
    let vod = vod(&ids(&user, &input.keys, input.selection.as_ref()).await?).await?;
    update(&user, &input.keys, input.selection.as_ref(), Update::Logo(input.logo)).await?;
    done(
        "Logo override updated",
        if vod {
            "The logo override URL has been updated for the selected VOD channels."
        } else {
            "The logo override URL has been updated for the selected channels."
        },
    )
}

pub async fn refresh_logo_cache(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    if vod(&ids).await? {
        let cleared = bulk::refresh_logo_cache(&ids, true).await?;
        toast(
            "success",
            "Selected VOD cache refreshed",
            Some(&format!("Removed {cleared} cache file(s) for selected VOD resources.")),
        )?;
        return Ok(Redirect::back());
    }
    let cleared = bulk::refresh_logo_cache(&ids, false).await?;
    // Not translated in the editor
    toast(
        "success",
        "Selected logo cache refreshed",
        Some(&format!("Removed {cleared} cache file(s) for selected channels.")),
    )?;
    Ok(Redirect::back())
}

/// "Map EPG to selected" (`MapChannelsToEpg` with `ids`).
pub async fn map(
    user: Authenticated<User>,
    ValidAll(inputs, _): ValidAll<(MapSettings, MapEpg)>,
) -> laravel::Result<Redirect> {
    let ids = ids(&user, &inputs.0.keys, inputs.0.selection.as_ref()).await?;
    epg_maps::map_selected(&user, ids, &inputs).await?;
    Ok(Redirect::back())
}

pub async fn unmap(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    bulk::unmap_epg(&ids, fresh_timestamp().await?).await?;
    done(
        "EPG Channel mapping removed",
        "Channel mapping removed for the selected channels.",
    )
}

pub async fn enable_epg_mapping(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    update(
        &user,
        &input.keys,
        input.selection.as_ref(),
        Update::EpgMapEnabled(true),
    )
    .await?;
    done(
        "EPG map re-enabled for selected channels",
        "The EPG map has been re-enabled for the selected channels.",
    )
}

pub async fn disable_epg_mapping(
    user: Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    update(
        &user,
        &input.keys,
        input.selection.as_ref(),
        Update::EpgMapEnabled(false),
    )
    .await?;
    done(
        "EPG map disabled for selected channels",
        "The EPG map has been disabled for the selected channels.",
    )
}

#[laravel::input]
#[validate(anyone)]
pub struct AedForm {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<Selection>,
    #[validate(required, label = "AED Profile")]
    aed_profile_id: Option<String>,
}

pub async fn aed_profile(user: Authenticated<User>, Valid(input): Valid<AedForm>) -> laravel::Result<Redirect> {
    let id = input.aed_profile_id.as_deref().and_then(|id| id.parse::<i64>().ok());
    let profile = AedProfile::query()
        .filter(AedProfile::id.eq(id.unwrap_or_default()) & AedProfile::user_id.eq(user.id))
        .first()
        .await?
        .or_abort(404)?;
    update(
        &user,
        &input.keys,
        input.selection.as_ref(),
        Update::AedProfile(Some(profile.id)),
    )
    .await?;
    done(
        "AED Profile assigned",
        "The AED profile has been assigned to the selected channels.",
    )
}

pub async fn remove_aed_profile(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    update(&user, &input.keys, input.selection.as_ref(), Update::AedProfile(None)).await?;
    done(
        "AED Profile removed",
        "The AED profile has been removed from the selected channels.",
    )
}

#[laravel::input]
#[validate(anyone)]
pub struct ShiftForm {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<Selection>,
    #[validate(required, min_value(0), label = "Timeshift value")]
    shift: Option<i64>,
}

pub async fn timeshift(user: Authenticated<User>, Valid(input): Valid<ShiftForm>) -> laravel::Result<Redirect> {
    let shift = input.shift.unwrap_or_default();
    update(&user, &input.keys, input.selection.as_ref(), Update::Shift(shift)).await?;
    // Not translated in the editor
    toast(
        "success",
        "Timeshift updated",
        Some(&format!("Timeshift set to {shift} for the selected channels.")),
    )?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct EpgShiftForm {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<Selection>,
    #[validate(required, label = "EPG Shift value")]
    tvg_shift: Option<serde_json::Value>,
}

pub async fn epg_shift(user: Authenticated<User>, Valid(input): Valid<EpgShiftForm>) -> laravel::Result<Redirect> {
    // `numeric`, saved as its string (`(string) $data['tvg_shift']`)
    let shift = input
        .tvg_shift
        .as_ref()
        .map(crate::support::json::to_string)
        .unwrap_or_default();
    if !shift.trim().parse::<f64>().is_ok_and(f64::is_finite) {
        laravel::validation::invalid!(tvg_shift => lang::trans(
            "The :attribute field must be a number.",
            &[("attribute", &lang::get("EPG Shift value"))],
        ));
    }
    update(
        &user,
        &input.keys,
        input.selection.as_ref(),
        Update::TvgShift(shift.clone()),
    )
    .await?;
    // Not translated in the editor
    toast(
        "success",
        "EPG Shift updated",
        Some(&format!("EPG Shift set to {shift} for the selected channels.")),
    )?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct TvgIdForm {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<Selection>,
    #[validate(max_length(255), label = "TVG ID")]
    stream_id_custom: Option<String>,
}

pub async fn tvg_id(user: Authenticated<User>, Valid(input): Valid<TvgIdForm>) -> laravel::Result<Redirect> {
    let count = update(
        &user,
        &input.keys,
        input.selection.as_ref(),
        Update::StreamIdCustom(input.stream_id_custom),
    )
    .await?;
    updated("TVG ID updated", count)
}

#[laravel::input]
#[validate(anyone)]
pub struct StreamProfileForm {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<Selection>,
    stream_profile_id: Option<String>,
    #[serde(default)]
    overwrite_existing: bool,
}

pub async fn stream_profile(
    user: Authenticated<User>,
    Valid(input): Valid<StreamProfileForm>,
) -> laravel::Result<Redirect> {
    let id = match input.stream_profile_id.as_deref().filter(|id| !id.is_empty()) {
        Some(id) => Some(
            StreamProfile::query()
                .filter(StreamProfile::id.eq(id.parse::<i64>().unwrap_or_default()))
                .filter(StreamProfile::user_id.eq(user.id))
                .first()
                .await?
                .or_abort(404)?
                .id,
        ),
        None => None,
    };
    let count = update(
        &user,
        &input.keys,
        input.selection.as_ref(),
        Update::StreamProfile(id, input.overwrite_existing),
    )
    .await?;
    updated("Stream profile updated", count)
}

#[laravel::input]
#[validate(anyone)]
pub struct TvgTypeForm {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<Selection>,
    #[validate(max_length(255), label = "TVG Type")]
    tvg_type: Option<String>,
}

pub async fn tvg_type(user: Authenticated<User>, Valid(input): Valid<TvgTypeForm>) -> laravel::Result<Redirect> {
    let count = update(
        &user,
        &input.keys,
        input.selection.as_ref(),
        Update::TvgType(input.tvg_type),
    )
    .await?;
    updated("TVG Type updated", count)
}

pub async fn enable_merge(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    update(&user, &input.keys, input.selection.as_ref(), Update::CanMerge(true)).await?;
    done(
        "Merge re-enabled for selected channels",
        "The merge has been re-enabled for the selected channels. They can now be merged during \"Merge Same ID\" jobs.",
    )
}

pub async fn disable_merge(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    update(&user, &input.keys, input.selection.as_ref(), Update::CanMerge(false)).await?;
    done(
        "Merge disabled for selected channels",
        "The merge has been disabled for the selected channels. They will not be merged during \"Merge Same ID\" jobs.",
    )
}

#[laravel::query]
pub struct MasterSearch {
    search: Option<String>,
}

/// The master channel search: the user's channels by title, name or ID, 50 at most, labeled
/// "{title} [{playlist}]".
pub async fn failover_masters(
    user: Authenticated<User>,
    Query(query): Query<MasterSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let search = query.search.unwrap_or_default();
    let search = search.trim();
    if search.is_empty() {
        return Ok(Json(Vec::new()));
    }
    // `auth()->user()->channels()`, live and VOD alike
    let channels = bulk::query()
        .filter(Channel::user_id.eq(user.id))
        .filter(laravel::db::any(
            [
                "title",
                "title_custom",
                "name",
                "name_custom",
                "stream_id",
                "stream_id_custom",
            ]
            .map(|column| laravel::db::col(column).contains(search)),
        ))
        .with(Channel::playlist)
        .limit(50)
        .get()
        .await?;
    Ok(Json(
        channels
            .iter()
            .map(|channel| {
                let title = channel
                    .title_custom
                    .clone()
                    .filter(|title| !title.is_empty())
                    .or_else(|| channel.title.clone())
                    .unwrap_or_default();
                let playlist = channel
                    .playlist
                    .as_ref()
                    .map_or("Unknown", |playlist| playlist.name.as_str());
                Choice::new(&channel.id.to_string(), &format!("{title} [{playlist}]"))
            })
            .collect(),
    ))
}

#[laravel::input]
#[validate(anyone)]
pub struct FailoverForm {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<Selection>,
    #[validate(required, label = "Search for master channel")]
    master_channel_id: Option<String>,
}

/// "Add as failover" (`AddChannelFailovers`).
pub async fn failover(user: Authenticated<User>, Valid(input): Valid<FailoverForm>) -> laravel::Result<Redirect> {
    let master_id = input.master_channel_id.as_deref().and_then(|id| id.parse::<i64>().ok());
    let master = bulk::query()
        .filter(Channel::id.eq(master_id.unwrap_or_default()) & Channel::user_id.eq(user.id))
        .first()
        .await?
        .or_abort(404)?;
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    bulk::add_failovers(&ids, &master, fresh_timestamp().await?).await?;
    done(
        "Channels as failover",
        "The selected channels have been added as failovers.",
    )
}

pub async fn enable_probing(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let vod = vod(&ids(&user, &input.keys, input.selection.as_ref()).await?).await?;
    update(&user, &input.keys, input.selection.as_ref(), Update::ProbeEnabled(true)).await?;
    done(
        "Stream probing enabled",
        if vod {
            "Stream probing has been enabled for the selected VOD streams."
        } else {
            "Stream probing has been enabled for the selected channels."
        },
    )
}

pub async fn disable_probing(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let vod = vod(&ids(&user, &input.keys, input.selection.as_ref()).await?).await?;
    update(
        &user,
        &input.keys,
        input.selection.as_ref(),
        Update::ProbeEnabled(false),
    )
    .await?;
    done(
        "Stream probing disabled",
        if vod {
            "Stream probing has been disabled for the selected VOD streams."
        } else {
            "Stream probing has been disabled for the selected channels."
        },
    )
}

/// "Probe Streams" (`ProbeChannels`, then `ProbeChannelStreams` with the channel ids).
pub async fn probe(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    if vod(&ids).await? {
        probe_vod(&user, ids).await?;
        return done(
            "Stream probing started",
            "Stream probing is running in the background. You will be notified once the process is complete.",
        );
    }
    probe_live((!ids.is_empty()).then_some(ids)).await?;
    done(
        "Stream probing started",
        "Stream probing is running in the background. You will be notified once the process is complete.",
    )
}

/// `ProbeChannelStreams(channelIds: $ids)`: the live channels probed.
pub(super) async fn probe_live(channel_ids: Option<Vec<i64>>) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    // `rustOptions(null)`: no playlist, so its defaults
    ProbeLiveStreams {
        options: LiveOptions {
            playlist_id: 0,
            channel_ids: channel_ids.clone(),
            only_unprobed: true,
            include_disabled: false,
            probe_timeout: 15,
            use_batching: false,
            batch_concurrency: crate::config::editor().queue_max_processes(),
            throttle: crate::playlist::xtream_connection::provider_throttle(&settings),
        },
        timezone: Some(settings.timezone_name()),
        context: json!({ "sync_run_id": null, "channel_ids": channel_ids }),
    }
    .dispatch()
    .await?;
    Ok(())
}

pub async fn enable(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    update(&user, &input.keys, input.selection.as_ref(), Update::Enabled(true)).await?;
    done("Selected channels enabled", "The selected channels have been enabled.")
}

pub async fn disable(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    update(&user, &input.keys, input.selection.as_ref(), Update::Enabled(false)).await?;
    done(
        "Selected channels disabled",
        "The selected channels have been disabled.",
    )
}

/// `RustWorker::probeItems()`: the named VOD, probed again even when probed before.
pub(in crate::http::handlers::ui::content) async fn probe_vod(user: &User, ids: Vec<i64>) -> laravel::Result<()> {
    probe_items(user, ids, Vec::new()).await
}

/// `RustWorker::probeItems()`: the named VOD channels and episodes, probed again even when
/// probed before.
pub(in crate::http::handlers::ui::content) async fn probe_items(
    user: &User,
    channel_ids: Vec<i64>,
    episode_ids: Vec<i64>,
) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    ProbeVodStreams {
        options: VodOptions {
            playlist_id: 0,
            is_series_probe: channel_ids.is_empty() && !episode_ids.is_empty(),
            only_unprobed: false,
            include_disabled: true,
            retry_failed_after_days: 7,
            failure_threshold: 0,
            series_group_column: None,
            probe_timeout: 15,
            use_batching: false,
            batch_concurrency: crate::config::editor().queue_max_processes(),
            throttle: crate::playlist::xtream_connection::provider_throttle(&settings),
            channel_ids: Some(channel_ids.clone()),
            episode_ids: Some(episode_ids.clone()),
        },
        timezone: Some(settings.timezone_name()),
        context: json!({
            "sync_run_id": null,
            "channel_ids": channel_ids,
            "episode_ids": episode_ids,
            "notify_user_id": user.id,
        }),
    }
    .dispatch()
    .await?;
    Ok(())
}
