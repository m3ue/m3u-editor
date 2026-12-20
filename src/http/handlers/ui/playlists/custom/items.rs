//! A custom playlist's Live Channels, VOD and Series (`ChannelsRelationManager`,
//! `VodRelationManager`, `SeriesRelationManager`): attached and detached, their pivot sort order
//! (and a channel's number) edited, and added to a custom group (or category); channels are also
//! renumbered and sorted inside this playlist only.

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::validation::{Sometimes, invalid};

use super::super::combined::{self, CombinedPlaylist};
use super::{KIND, has_pooled_sources};
use crate::custom_playlist::items::Request as ItemsRequest;
use crate::custom_playlist::processing;
use crate::http::handlers::ui::content::channels::form::channel_label;
use crate::http::handlers::ui::content::channels::{numeric, valid_channel_number};
use crate::http::handlers::ui::content::custom_playlist::Members;
use crate::http::handlers::ui::content::selection;
use crate::http::handlers::ui::resource::list::{self, Reorder};
use crate::http::handlers::ui::resource::{Choice, persistent_toast, toast};
use crate::jobs::{AddItemsToCustomPlaylist, DetachItemsFromCustomPlaylist, SyncPlexDvr};
use crate::models::{Channel, Playlist, Series, User};
use crate::playlist::import::rules::channel_number;
use crate::support::lang;

/// The relation's routes, under `/custom-playlists/{record}/items/` (`live`, `vod` and `series`).
pub(super) fn routes(route: &mut Router) {
    route.get(
        "/custom-playlists/{record}/items/{items}/attach-options",
        attach_options,
    );
    route.post("/custom-playlists/{record}/items/{items}/attach", attach);
    route.post("/custom-playlists/{record}/items/{items}/reorder", reorder);
    route.middleware(selection::timeout()).group(|route| {
        route.post("/custom-playlists/{record}/items/{items}/recount", recount);
        route.post("/custom-playlists/{record}/items/{items}/sort", sort);
        route.post("/custom-playlists/{record}/items/{items}/group", add_to_group);
        route.delete("/custom-playlists/{record}/items/{items}", detach_selected);
    });
    route.put("/custom-playlists/{record}/items/{items}/{key}/pivot", pivot);
    route.delete("/custom-playlists/{record}/items/{items}/{key}", detach);
}

/// The playlist and the relation (`live`, `vod` or `series`).
async fn find(user: &User, id: i64, items: &str) -> laravel::Result<(CombinedPlaylist, Members)> {
    let members = Members::parse(items).or_abort(404)?;
    Ok((combined::find(KIND, user, id).await?, members))
}

/// The pivot table and its item column.
fn pivot_table(members: Members) -> (&'static str, &'static str) {
    match members {
        Members::Series => ("series_custom_playlist", "series_id"),
        Members::Live | Members::Vod => ("channel_custom_playlist", "channel_id"),
    }
}

/// The add and detach jobs' item type.
fn item_type(members: Members) -> &'static str {
    match members {
        Members::Series => "series",
        Members::Live | Members::Vod => "channel",
    }
}

/// The user's items of the relation among `keys`, or every row of Select all's query (from
/// this relation's list).
async fn owned(
    user: &User,
    keys: &[String],
    selection: Option<&list::Selection>,
    members: Members,
) -> laravel::Result<Vec<i64>> {
    if let Some(selection) = selection {
        let expected = match members {
            Members::Live => selection::List::Live,
            Members::Vod => selection::List::Vod,
            Members::Series => selection::List::Series,
        };
        if selection::list(selection)? != expected {
            laravel::validation::invalid!(selection => crate::support::lang::get("The selection is invalid."));
        }
        return match members {
            Members::Series => selection::series_ids(user, selection).await,
            Members::Live | Members::Vod => selection::channel_ids(user, selection).await,
        };
    }
    let ids: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    match members {
        Members::Series => {
            Series::query()
                .filter(Series::user_id.eq(user.id) & Series::id.is_in(ids))
                .order_by(Series::id.asc())
                .pluck(Series::id)
                .await
        }
        Members::Live | Members::Vod => {
            Channel::query()
                .filter(
                    Channel::user_id.eq(user.id) & Channel::is_vod.eq(members == Members::Vod) & Channel::id.is_in(ids),
                )
                .order_by(Channel::id.asc())
                .pluck(Channel::id)
                .await
        }
    }
}

/// The playlist's items among `ids`, a chunk at a time (a Select all can pass a whole provider).
async fn attached(playlist_id: i64, members: Members, ids: &[i64]) -> laravel::Result<Vec<i64>> {
    let (pivot, key) = pivot_table(members);
    let mut attached = Vec::new();
    for chunk in ids.chunks(5000) {
        attached.extend(
            db::table(pivot)
                .filter(col("custom_playlist_id").eq(playlist_id))
                .filter(col(key).is_in(chunk))
                .pluck::<i64>(key)
                .await?,
        );
    }
    Ok(attached)
}

/// The playlist's tags of the relation's items (`groupTags()` or `categoryTags()`).
async fn tag_ids(playlist: &CombinedPlaylist, members: Members) -> laravel::Result<Vec<i64>> {
    let tag_type = match members {
        Members::Series => format!("{}-category", playlist.uuid),
        Members::Live | Members::Vod => playlist.uuid.clone(),
    };
    Ok(crate::custom_playlist::duplicate::tags_of(playlist.id, &tag_type)
        .await?
        .into_iter()
        .map(|(id, _, _)| id)
        .collect())
}

#[laravel::query]
pub struct AttachSearch {
    search: Option<String>,
}

/// The Attach select's search (`getSearchResultsUsing()`): the user's channels of the kind by
/// title, name or ID (or their overrides), or series by name, cast, plot or genre, 50 at most,
/// labeled with their playlist. Those already attached aren't offered again.
pub async fn attach_options(
    Authenticated(user): Authenticated<User>,
    Params((id, items)): Params<(i64, String)>,
    Query(query): Query<AttachSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let (playlist, members) = find(&user, id, &items).await?;
    let Some(term) = query.search.as_deref().map(str::trim).filter(|term| !term.is_empty()) else {
        return Ok(Json(Vec::new()));
    };
    let (pivot, key) = pivot_table(members);
    let attached = db::table(pivot)
        .select([key])
        .filter(col("custom_playlist_id").eq(playlist.id));
    // `LOWER(...) LIKE`: case-insensitive
    let pattern = format!(
        "%{}%",
        term.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
    );
    if members == Members::Series {
        let series = Series::query()
            .with(Series::playlist)
            .filter(Series::user_id.eq(user.id))
            .filter(col("series.id").is_not_in(attached))
            .filter(db::any(
                ["name", "cast", "plot", "genre"].map(|column| col(column).like(pattern.as_str())),
            ))
            .limit(50)
            .get()
            .await?;
        let unknown = lang::get("Unknown");
        let choices = series
            .iter()
            .map(|series| {
                let playlist = series
                    .playlist
                    .as_ref()
                    .map(|playlist: &Playlist| playlist.name.as_str());
                let label = format!(
                    "{} [{}]",
                    series.name.as_deref().unwrap_or_default(),
                    playlist.unwrap_or(&unknown)
                );
                Choice::new(&series.id.to_string(), &label)
            })
            .collect();
        return Ok(Json(choices));
    }
    let channels = Channel::query()
        .filter(Channel::user_id.eq(user.id) & Channel::is_vod.eq(members == Members::Vod))
        .filter(col("channels.id").is_not_in(attached))
        .filter(db::any(
            [
                "title",
                "title_custom",
                "name",
                "name_custom",
                "stream_id",
                "stream_id_custom",
            ]
            .map(|column| col(column).like(pattern.as_str())),
        ))
        .limit(50)
        .get()
        .await?;
    let mut choices = Vec::with_capacity(channels.len());
    for channel in &channels {
        choices.push(Choice::new(&channel.id.to_string(), &channel_label(channel).await?));
    }
    Ok(Json(choices))
}

#[laravel::input]
#[validate(anyone)]
pub struct AttachForm {
    #[validate(required, label = "Channel")]
    record_ids: Vec<String>,
}

/// "Attach" (`AttachAction`), then the proxy switched on when the playlist now has pooled
/// sources (`after()`).
pub async fn attach(
    Authenticated(user): Authenticated<User>,
    Params((id, items)): Params<(i64, String)>,
    Valid(input): Valid<AttachForm>,
) -> laravel::Result<Redirect> {
    let (playlist, members) = find(&user, id, &items).await?;
    let ids = owned(&user, &input.record_ids, None, members).await?;
    if ids.is_empty() {
        invalid!(record_ids => lang::trans("The selected :attribute is invalid.", &[("attribute", &lang::get("Channel"))]));
    }
    // Once each (the panel's select offered attached ones again, and attached them twice)
    let already = attached(playlist.id, members, &ids).await?;
    let (pivot, key) = pivot_table(members);
    for item_id in ids.into_iter().filter(|id| !already.contains(id)) {
        db::table(pivot)
            .insert(Values::new().set(key, item_id).set("custom_playlist_id", playlist.id))
            .await?;
    }
    toast("success", "Attached", None)?;
    if members != Members::Series && !playlist.enable_proxy && has_pooled_sources(playlist.id).await? {
        db::table(KIND.table())
            .filter(col("id").eq(playlist.id))
            .update(Values::new().set("enable_proxy", true))
            .await?;
        persistent_toast(
            "info",
            "Proxy Enabled",
            Some(&lang::get(
                "Proxy mode was automatically enabled because this playlist now contains channels from source playlists with Provider Profiles enabled.",
            )),
        )?;
    }
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct PivotCells {
    sort: Sometimes<Option<String>>,
    channel: Sometimes<Option<String>>,
}

/// The Sort Order and Channel cells (`updateExistingPivot()`): a live channel's number may be a
/// sub-channel (`ChannelNumber::toPivotAttributes()`), a VOD's is a whole number.
pub async fn pivot(
    Authenticated(user): Authenticated<User>,
    Params((id, items, key)): Params<(i64, String, i64)>,
    Valid(input): Valid<PivotCells>,
) -> laravel::Result<Redirect> {
    let (playlist, members) = find(&user, id, &items).await?;
    laravel::abort_if(attached(playlist.id, members, &[key]).await?.is_empty(), 404)?;
    let blank = |value: Option<String>| value.filter(|value| !value.trim().is_empty());
    let mut values = Values::new();
    let mut dirty = false;
    if let Sometimes::Present(sort) = input.sort {
        let sort = match blank(sort).map(|sort| numeric(&sort, "Sort Order", true)) {
            None => None,
            Some(Ok(sort)) => Some(sort),
            Some(Err(message)) => invalid!(sort => message),
        };
        values = values.set("sort", sort);
        dirty = true;
    }
    if let Sometimes::Present(number) = input.channel
        && members != Members::Series
    {
        let number = blank(number);
        if members == Members::Vod {
            let number = match number.as_deref().map(|number| number.trim().parse::<i64>()) {
                None => None,
                Some(Ok(number)) if number >= 0 => Some(number),
                Some(Ok(_)) => invalid!(channel => lang::trans(
                    "The :attribute field must be at least :min.",
                    &[("attribute", &"channel"), ("min", &0)],
                )),
                Some(Err(_)) => invalid!(channel => lang::trans(
                    "The :attribute field must be an integer.",
                    &[("attribute", &"channel")],
                )),
            };
            values = values.set("channel_number", number);
        } else {
            if let Some(number) = number.as_deref()
                && !valid_channel_number(number)
            {
                invalid!(channel => lang::get("Use a whole number, or a sub-channel like 5.1."));
            }
            let (major, minor) = channel_number(number.map(serde_json::Value::String).as_ref());
            values = values.set("channel_number", major).set("channel_minor", minor);
        }
        dirty = true;
    }
    if dirty {
        let (pivot, item) = pivot_table(members);
        db::table(pivot)
            .filter(col("custom_playlist_id").eq(playlist.id))
            .filter(col(item).eq(key))
            .update(values)
            .await?;
    }
    Ok(Redirect::back())
}

/// "Detach" (`DetachFromCustomPlaylist`): out of the playlist and off its groups, now.
pub async fn detach(
    Authenticated(user): Authenticated<User>,
    Params((id, items, key)): Params<(i64, String, i64)>,
) -> laravel::Result<Redirect> {
    let (playlist, members) = find(&user, id, &items).await?;
    let ids = owned(&user, &[key.to_string()], None, members).await?;
    let tag_ids = tag_ids(&playlist, members).await?;
    crate::custom_playlist::items::detach(playlist.id, item_type(members), &ids, &tag_ids).await?;
    toast("success", "Detached", None)?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct SelectedChannels {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<list::Selection>,
}

/// "Detach Selected" (`DetachSelectedFromCustomPlaylist`), queued.
pub async fn detach_selected(
    Authenticated(user): Authenticated<User>,
    Params((id, items)): Params<(i64, String)>,
    Valid(input): Valid<SelectedChannels>,
) -> laravel::Result<Redirect> {
    let (playlist, members) = find(&user, id, &items).await?;
    let ids = owned(&user, &input.keys, input.selection.as_ref(), members).await?;
    DetachItemsFromCustomPlaylist {
        request: ItemsRequest {
            user_id: user.id,
            custom_playlist_id: playlist.id,
            ids,
            data: serde_json::json!({ "playlist": playlist.id }),
            r#type: item_type(members).to_owned(),
        },
    }
    .dispatch()
    .await?;
    toast(
        "info",
        "Detaching from playlist",
        Some(&lang::get(if members == Members::Series {
            "The selected series are being detached from the custom playlist in the background. You will be notified when complete."
        } else {
            "The selected channels are being detached from the custom playlist in the background. You will be notified when complete."
        })),
    )?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct RecountForm {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<list::Selection>,
    #[validate(required, label = "Start Number")]
    start: Option<i64>,
}

/// "Renumber Channels" (`RecountCustomPlaylist`): numbers inside this playlist only.
pub async fn recount(
    Authenticated(user): Authenticated<User>,
    Params((id, items)): Params<(i64, String)>,
    Valid(input): Valid<RecountForm>,
) -> laravel::Result<Redirect> {
    let (playlist, members) = find(&user, id, &items).await?;
    laravel::abort_if(members == Members::Series, 404)?;
    let ids = owned(&user, &input.keys, input.selection.as_ref(), members).await?;
    processing::recount(playlist.id, &ids, input.start.unwrap_or(1)).await?;
    SyncPlexDvr::queue_if_configured(None, "custom_playlist_recount").await?;
    toast(
        "success",
        "Custom Playlist Channels Renumbered",
        Some(&lang::get(
            "The selected channels were renumbered for this custom playlist only.",
        )),
    )?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct SortForm {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<list::Selection>,
    #[validate(required, one_of(["title", "name", "stream_id", "channel"]), label = "Sort By")]
    column: Option<String>,
    #[validate(required, one_of(["ASC", "DESC"]), label = "Sort Order")]
    sort: Option<String>,
}

/// "Sort Alpha" (`SortCustomPlaylist`): orders inside this playlist only.
pub async fn sort(
    Authenticated(user): Authenticated<User>,
    Params((id, items)): Params<(i64, String)>,
    Valid(input): Valid<SortForm>,
) -> laravel::Result<Redirect> {
    let (playlist, members) = find(&user, id, &items).await?;
    laravel::abort_if(members == Members::Series, 404)?;
    let ids = owned(&user, &input.keys, input.selection.as_ref(), members).await?;
    processing::sort_alpha(
        playlist.id,
        &ids,
        input.sort.as_deref().unwrap_or("ASC"),
        input.column.as_deref().unwrap_or("title"),
    )
    .await?;
    toast(
        "success",
        "Channels Sorted",
        Some(&lang::get("The selected channels have been sorted alphabetically.")),
    )?;
    Ok(Redirect::back())
}

/// The drag sort (`ReordersCustomPlaylistPivotSort`): the dragged page of the playlist's items,
/// in the order the table lists them (the pivot's sort, else the item's own), each taking one
/// of the sort orders they held into the pivot, so the change stays in this playlist.
pub async fn reorder(
    Authenticated(user): Authenticated<User>,
    Params((id, items)): Params<(i64, String)>,
    Valid(input): Valid<Reorder>,
) -> laravel::Result<Redirect> {
    let (playlist, members) = find(&user, id, &items).await?;
    let (pivot, key) = pivot_table(members);
    let id = playlist.id;
    // Raw, as the builder has no `COALESCE` over two tables' columns
    let (items, sort) = match members {
        Members::Series => (
            "series",
            db::raw!("COALESCE(series_custom_playlist.sort, series.sort::float8)"),
        ),
        Members::Live | Members::Vod => (
            "channels",
            db::raw!("COALESCE(channel_custom_playlist.sort, channels.sort)::float8"),
        ),
    };
    let mut rows = db::table(pivot)
        .join(items, col(format!("{items}.id")).eq(col(format!("{pivot}.{key}"))))
        .filter(col(format!("{pivot}.custom_playlist_id")).eq(id))
        .filter(col(format!("{items}.user_id")).eq(user.id));
    if members != Members::Series {
        rows = rows.filter(col("channels.is_vod").eq(members == Members::Vod));
    }
    let all = rows
        .select([col(format!("{pivot}.{key}")).alias("id"), sort.clone().alias("sort")])
        .order_by(sort.asc())
        .order_by(col(format!("{items}.id")).asc())
        .get::<(i64, Option<f64>)>()
        .await?;
    let changes = list::slots(&all, &input.keys());
    list::write_values(pivot, "sort", key, Some(("custom_playlist_id", id)), &changes).await?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct GroupForm {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<list::Selection>,
    #[validate(required, label = "Select group")]
    group: Option<String>,
}

/// "Add to custom group" (`AddToCustomPlaylist` in `select` mode), queued.
pub async fn add_to_group(
    Authenticated(user): Authenticated<User>,
    Params((id, items)): Params<(i64, String)>,
    Valid(input): Valid<GroupForm>,
) -> laravel::Result<Redirect> {
    let (playlist, members) = find(&user, id, &items).await?;
    let ids = owned(&user, &input.keys, input.selection.as_ref(), members).await?;
    AddItemsToCustomPlaylist {
        request: ItemsRequest {
            user_id: user.id,
            custom_playlist_id: playlist.id,
            ids,
            data: serde_json::json!({ "playlist": playlist.id, "mode": "select", "category": input.group }),
            r#type: item_type(members).to_owned(),
        },
    }
    .dispatch()
    .await?;
    if members == Members::Series {
        toast(
            "info",
            "Adding to category",
            Some(&lang::get(
                "The selected series are being added to the custom category in the background. You will be notified when complete.",
            )),
        )?;
    } else {
        toast(
            "info",
            "Adding to group",
            Some(&lang::get(
                "The selected channels are being added to the custom group in the background. You will be notified when complete.",
            )),
        )?;
    }
    Ok(Redirect::back())
}
