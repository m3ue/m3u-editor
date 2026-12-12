//! Easy Editor (`App\Filament\Pages\EasyEditor`, with its `GroupsPane` and `ChannelsPane`): a
//! playlist's live or VOD groups on the left, with their names, Auto Enable, drag sort and the
//! per-group channel actions, and the picked group's channels on the right, also drag sorted,
//! whose rows can be dragged onto a group to move them there. Channels are always edited one
//! group at a time, as a playlist can hold tens of thousands.

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel_rust_wayfinder::Page;
use serde_json::Value;

use super::groups::Kind;
use super::{channels, vods};
use crate::http::handlers::ui::resource::list::{self, fresh_timestamp};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, Row, Table, TableQuery, Tone, Variant, toast,
};
use crate::http::query;
use crate::models::{Channel, Group, Playlist, User};
use crate::playlist::groups::{self as group_actions, groups as all_groups};
use crate::support::lang;

pub(super) fn routes(route: &mut Router) {
    route.get("/easy-editor", index);
    route.post("/easy-editor/groups", store_group);
    route.post("/easy-editor/groups/reorder", reorder_groups);
    route.post("/easy-editor/groups/renumber", renumber);
    route.post("/easy-editor/groups/{record}/move", move_channel);
    route.post("/easy-editor/channels/reorder", reorder_channels);
}

#[derive(Page)]
#[page("easy-editor/Index")]
pub struct EasyEditor {
    title: String,
    subheading: String,
    playlists: Vec<Choice>,
    playlist_id: Option<i64>,
    content_type: String,
    selected_group: Option<i64>,
    group_name: Option<String>,
    groups: Option<Table>,
    channels: Option<Table>,
}

fn kind(content_type: &str) -> Kind {
    if content_type == "vod" { Kind::Vod } else { Kind::Live }
}

/// The user's groups of a kind in a playlist, not merged ones (`GroupsPane::baseQuery()`).
fn pane_groups(user: &User, kind: Kind, playlist_id: i64) -> db::Builder<Group> {
    all_groups().filter(
        Group::user_id.eq(user.id)
            & Group::kind.eq(kind.r#type())
            & Group::is_merged.eq(false)
            & Group::playlist_id.eq(playlist_id),
    )
}

/// The page's URL for a playlist, content type and group.
fn page_url(playlist_id: i64, content_type: &str, group: Option<i64>) -> String {
    match group {
        Some(group) => format!("/easy-editor?playlistId={playlist_id}&contentType={content_type}&group={group}"),
        None => format!("/easy-editor?playlistId={playlist_id}&contentType={content_type}"),
    }
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let query = query::Query::from_request(&request);
    let playlists: Vec<Playlist> = Playlist::query()
        .filter(Playlist::user_id.eq(user.id))
        .order_by(Playlist::name.asc())
        .get()
        .await?;
    let content_type = match query.get("contentType") {
        Some("vod") => "vod",
        _ => "live",
    };
    let kind = kind(content_type);
    let playlist_id = query
        .get("playlistId")
        .and_then(|id| id.parse::<i64>().ok())
        .filter(|id| playlists.iter().any(|playlist| playlist.id == *id))
        .or_else(|| playlists.first().map(|playlist| playlist.id));

    let mut selected = None;
    let mut groups_table = None;
    let mut channels_table = None;
    if let Some(playlist_id) = playlist_id {
        if let Some(group_id) = query.get("group").and_then(|id| id.parse::<i64>().ok()) {
            selected = pane_groups(&user, kind, playlist_id)
                .filter(Group::id.eq(group_id))
                .first()
                .await?;
        }
        let selected_id = selected.as_ref().map(|group| group.id);
        groups_table = Some(groups_table_for(&user, kind, playlist_id, content_type, selected_id, &query).await?);
        if let Some(group_id) = selected_id {
            let root_url = crate::http::base_url::root_url(&request);
            let prefixed = query.prefixed("channels_");
            channels_table = Some(match kind {
                Kind::Live => {
                    let channel_query = serde_json::from_value(prefixed).unwrap_or_default();
                    channels::group_table(&user, group_id, &channel_query, &root_url).await?
                }
                Kind::Vod => {
                    let vod_query = serde_json::from_value(prefixed).unwrap_or_default();
                    vods::group_table(&user, group_id, &vod_query, &root_url).await?
                }
            });
        }
    }

    Ok(EasyEditor {
        title: lang::get("Easy Editor"),
        subheading: lang::get(
            "Use the sort buttons on the tables to enable drag-and-drop sorting. Sort groups and channels as needed to define the output order of your playlist.",
        ),
        playlists: playlists
            .iter()
            .map(|playlist| Choice::new(&playlist.id.to_string(), &playlist.name))
            .collect(),
        playlist_id,
        content_type: content_type.to_owned(),
        selected_group: selected.as_ref().map(|group| group.id),
        group_name: selected.and_then(|group| group.name),
        groups: groups_table,
        channels: channels_table,
    }
    .render())
}

/// The groups pane (`GroupsPane::table()`).
async fn groups_table_for(
    user: &User,
    kind: Kind,
    playlist_id: i64,
    content_type: &str,
    selected: Option<i64>,
    query: &query::Query,
) -> laravel::Result<Table> {
    let path = kind.path();
    let page_query: TableQuery = serde_json::from_value(query.prefixed("groups_")).unwrap_or_default();
    let records = pane_groups(user, kind, playlist_id).order_by(Group::sort_order.asc());
    let records = match kind {
        Kind::Live => records.with_count((Group::live_channels, Group::enabled_live_channels)),
        Kind::Vod => records.with_count((Group::vod_channels, Group::enabled_vod_channels)),
    };
    let (records, _, pagination) = resource::paginate(records, &page_query, &["name"], &[], "id").await?;

    let rows = records
        .iter()
        .map(|group| {
            let (total, enabled) = match kind {
                Kind::Live => (group.live_channels.count(), group.enabled_live_channels.count()),
                Kind::Vod => (group.vod_channels.count(), group.enabled_vod_channels.count()),
            };
            let picked = selected == Some(group.id);
            let mut offered = vec!["select", "edit", "enable", "disable", "sort"];
            if group.custom {
                offered.push("delete");
            }
            Row::new(group.id.to_string())
                .cell("name", group.name.clone())
                .placeholder("name", group.name_internal.clone().unwrap_or_default())
                .cell("channels_count", total)
                .description("channels_count", lang::trans(":count enabled", &[("count", &enabled)]))
                .cell("enabled", group.enabled.unwrap_or(false))
                .cell("custom", if group.custom { "1" } else { "0" })
                .url("select", page_url(playlist_id, content_type, Some(group.id)))
                .action(
                    Action::visit(
                        "select",
                        "Show channels",
                        page_url(playlist_id, content_type, Some(group.id)),
                    )
                    .icon(if picked { Icon::Eye } else { Icon::EyeOff })
                    .icon_only()
                    .variant(if picked { Variant::Default } else { Variant::Ghost }),
                )
                .actions(&offered)
        })
        .collect();

    let sort_options = [
        ("title", "Title (or override if set)"),
        ("name", "Name (or override if set)"),
        ("stream_id", "ID (or override if set)"),
        ("channel", "Channel No."),
    ];
    let menu = vec![
        Action::visit("edit", "Edit", format!("{path}/{{key}}/edit")).icon(Icon::Pencil),
        Action::post(
            "enable",
            "Enable all channels",
            format!("{path}/{{key}}/enable-channels"),
        )
        .icon(Icon::CircleCheck)
        .confirm(
            "Enable all channels",
            Some("Are you sure you would like to do this?"),
            "Confirm",
        ),
        Action::post(
            "disable",
            "Disable all channels",
            format!("{path}/{{key}}/disable-channels"),
        )
        .icon(Icon::CircleX)
        .confirm(
            "Disable all channels",
            Some("Are you sure you would like to do this?"),
            "Confirm",
        ),
        Action::post("sort", "Sort channels A-Z", format!("{path}/{{key}}/sort"))
            .icon(Icon::ArrowDownAZ)
            .confirm("Sort channels A-Z", None, "Submit")
            .field(
                Field::select(
                    "column",
                    "Sort by",
                    sort_options
                        .iter()
                        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned())),
                )
                .required()
                .default("title"),
            )
            .field(
                Field::select(
                    "sort",
                    "Direction",
                    [("ASC", "A to Z or 0 to 9"), ("DESC", "Z to A or 9 to 0")]
                        .iter()
                        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned())),
                )
                .required()
                .default("ASC"),
            ),
        Action::delete("delete", "Delete", format!("{path}/{{key}}"))
            .icon(Icon::Trash2)
            .variant(Variant::Destructive)
            .confirm(
                "Delete group",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
    ];

    let new_group = format!("/easy-editor/groups?playlistId={playlist_id}&contentType={content_type}");
    let renumber = format!("/easy-editor/groups/renumber?playlistId={playlist_id}&contentType={content_type}");
    Ok(Table {
        columns: vec![
            Column::text_input("name", "Name", format!("{path}/{{key}}/cells")),
            Column::badge("channels_count", "Channels"),
            Column::toggle("enabled", "Auto Enable", format!("{path}/{{key}}/flags"))
                .tooltip("Automatically enable newly added channels in this group"),
            Column::icon(
                "custom",
                "Custom",
                &[("1", Icon::Sparkles, Tone::Primary), ("0", Icon::Minus, Tone::Gray)],
            ),
        ],
        rows,
        search: page_query.search.clone().filter(|search| !search.trim().is_empty()),
        searchable: true,
        sort: None,
        pagination,
        header_actions: vec![
            Action::post("create", "New Group", new_group)
                .icon(Icon::Plus)
                .confirm("New Group", None, "Create")
                .field(Field::text("name", "Name").required()),
            Action::post("renumber", "Renumber all groups", renumber)
                .icon(Icon::Hash)
                .variant(Variant::Outline)
                .confirm(
                    "Renumber all groups",
                    Some("Renumber every channel across all groups in this playlist, in the current group and channel sort order."),
                    "Confirm",
                )
                .field(Field::number("start", "Start Number", Some(1), None).required().default("1"))
                .field(
                    Field::toggle("active_only", "Active channels only")
                        .help("When enabled, only active channels are renumbered; disabled channels keep their current numbers."),
                ),
        ],
        row_actions: vec![
            Action::visit("select", "Show channels", "/easy-editor").icon(Icon::EyeOff).icon_only(),
            Action::group("actions", "Actions", menu).icon_only(),
        ],
        bulk_actions: Vec::new(),
        empty: "No groups".to_owned(),
        record_action: Some("select".to_owned()),
        poll: None,
        filters: Vec::new(),
        tabs: Vec::new(),
        active_tab: None,
    })
}

/// Where the groups pane's header actions are: the page's playlist and content type.
#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct PaneQuery {
    #[serde(rename = "playlistId")]
    playlist_id: Option<i64>,
    #[serde(rename = "contentType")]
    content_type: Option<String>,
}

impl PaneQuery {
    async fn playlist(&self, user: &User) -> laravel::Result<Playlist> {
        Playlist::query()
            .filter(Playlist::id.eq(self.playlist_id.unwrap_or(0)) & Playlist::user_id.eq(user.id))
            .first()
            .await?
            .or_abort(404)
    }

    fn kind(&self) -> Kind {
        kind(self.content_type.as_deref().unwrap_or("live"))
    }
}

#[laravel::input]
#[validate(anyone)]
pub struct NewGroup {
    #[validate(required, max_length(255), label = "Name")]
    name: String,
}

/// "New Group": a custom group at the end of the playlist's groups.
pub async fn store_group(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<PaneQuery>,
    Valid(input): Valid<NewGroup>,
) -> laravel::Result<Redirect> {
    let playlist = query.playlist(&user).await?;
    let kind = query.kind();
    let last: Option<laravel::numeric::Decimal> = pane_groups(&user, kind, playlist.id).max(Group::sort_order).await?;
    let next = last.map_or(0.0, |last| group_actions::decimal(&last)) as i64 + 1;
    let now = fresh_timestamp().await?;
    laravel::model::create!(Group {
        name: Some(input.name.clone()),
        name_internal: Some(input.name.clone()),
        user_id: Some(user.id),
        playlist_id: Some(playlist.id),
        kind: Some(kind.r#type().to_owned()),
        enabled: Some(true),
        custom: true,
        sort_order: laravel::numeric::Decimal::from(next),
        created_at: Some(now),
        updated_at: Some(now),
    })
    .await?;
    toast("success", "Group created", None)?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct RenumberForm {
    #[validate(required, label = "Start Number")]
    start: i64,
    #[serde(default)]
    active_only: bool,
}

/// "Renumber all groups" (`SortService::bulkRecountGroupsByOrder()` over the pane's groups).
pub async fn renumber(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<PaneQuery>,
    Valid(input): Valid<RenumberForm>,
) -> laravel::Result<Redirect> {
    let playlist = query.playlist(&user).await?;
    let groups = pane_groups(&user, query.kind(), playlist.id)
        .order_by(Group::sort_order.asc())
        .get()
        .await?;
    group_actions::recount(groups, input.start, input.active_only).await?;
    toast("success", "Channels renumbered", None)?;
    Ok(Redirect::back())
}

/// What a drag reorder posts: the page's keys, in their new order.
#[laravel::input]
#[validate(anyone)]
pub struct Reorder {
    #[serde(default)]
    order: Vec<Value>,
}

impl Reorder {
    fn keys(&self) -> Vec<i64> {
        self.order
            .iter()
            .filter_map(|key| match key {
                Value::Number(number) => number.as_i64(),
                Value::String(text) => text.parse().ok(),
                _ => None,
            })
            .collect()
    }
}

/// The groups pane's drag sort: the dragged page spliced into the playlist's groups of that
/// kind (`ReordersVisiblePage`).
pub async fn reorder_groups(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Reorder>,
) -> laravel::Result<Redirect> {
    let keys = input.keys();
    let Some(first) = keys.first() else {
        return Ok(Redirect::back());
    };
    let group = all_groups()
        .filter(Group::id.eq(*first) & Group::user_id.eq(user.id) & Group::is_merged.eq(false))
        .first()
        .await?
        .or_abort(404)?;
    let kind = kind(group.kind.as_deref().unwrap_or("live"));
    let all: Vec<i64> = pane_groups(&user, kind, group.playlist_id.unwrap_or(0))
        .order_by(Group::sort_order.asc())
        .order_by(Group::id.asc())
        .pluck(Group::id)
        .await?;
    let dragged: Vec<i64> = keys.into_iter().filter(|key| all.contains(key)).collect();
    list::reorder("groups", "sort_order", all, &dragged).await?;
    Ok(Redirect::back())
}

/// The channels pane's drag sort: the dragged page spliced into its group's channels.
pub async fn reorder_channels(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Reorder>,
) -> laravel::Result<Redirect> {
    let keys = input.keys();
    let Some(first) = keys.first() else {
        return Ok(Redirect::back());
    };
    let channel = Channel::query()
        .filter(Channel::id.eq(*first) & Channel::user_id.eq(user.id))
        .first()
        .await?
        .or_abort(404)?;
    let Some(group_id) = channel.group_id else {
        return Ok(Redirect::back());
    };
    let all: Vec<i64> = Channel::query()
        .filter(
            Channel::user_id.eq(user.id)
                & Channel::group_id.eq(group_id)
                & Channel::is_vod.eq(channel.is_vod.unwrap_or(false)),
        )
        .order_by(col("sort").asc())
        .order_by(Channel::id.asc())
        .pluck(Channel::id)
        .await?;
    let dragged: Vec<i64> = keys.into_iter().filter(|key| all.contains(key)).collect();
    list::reorder("channels", "sort", all, &dragged).await?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct MoveChannel {
    key: Value,
}

/// A channel dropped on a group (`moveChannelToGroup()`): ownership, kind and playlist checked
/// again, so a tampered request can't move another's records.
pub async fn move_channel(
    Authenticated(user): Authenticated<User>,
    Params(group_id): Params<i64>,
    Valid(input): Valid<MoveChannel>,
) -> laravel::Result<Redirect> {
    let channel_id = match &input.key {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
    .unwrap_or(0);
    let Some(group) = all_groups()
        .filter(Group::id.eq(group_id) & Group::user_id.eq(user.id) & Group::is_merged.eq(false))
        .first()
        .await?
    else {
        return Ok(Redirect::back());
    };
    let is_vod = group.kind.as_deref() == Some("vod");
    let Some(channel) = Channel::query()
        .filter(Channel::id.eq(channel_id) & Channel::user_id.eq(user.id) & Channel::is_vod.eq(is_vod))
        .first()
        .await?
    else {
        return Ok(Redirect::back());
    };
    if channel.group_id == Some(group.id) {
        return Ok(Redirect::back());
    }
    if channel.playlist_id != group.playlist_id {
        toast(
            "warning",
            "Cannot move a channel to a group in a different playlist",
            None,
        )?;
        return Ok(Redirect::back());
    }
    Channel::query()
        .filter(Channel::id.eq(channel.id))
        .update_values(
            db::Values::new()
                .set("group", group.name.clone())
                .set("group_id", group.id)
                .set("updated_at", fresh_timestamp().await?),
        )
        .await?;
    let nonempty = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
    let title = nonempty(&channel.title_custom)
        .or_else(|| nonempty(&channel.title))
        .or_else(|| nonempty(&channel.name_custom))
        .or_else(|| nonempty(&channel.name))
        .unwrap_or_default();
    toast(
        "success",
        "Channel moved",
        Some(&lang::trans(
            ":channel moved to :group",
            &[("channel", &title), ("group", &group.name.clone().unwrap_or_default())],
        )),
    )?;
    Ok(Redirect::back())
}
