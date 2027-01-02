//! Groups and VOD Groups (`GroupResource`, `VodGroupResource`): a playlist's live or VOD groups,
//! one tab per playlist, with their editable names and sort orders, the Auto Enable switch,
//! and the actions on their channels (move, stream profile, renumber, sort, enable and
//! disable), Find & Replace, and new custom and merged groups.

pub(super) mod actions;
pub(in crate::http::handlers::ui::content) mod form;
pub(super) mod vod;

use std::collections::{BTreeMap, HashMap};

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::validation::Sometimes;
use laravel_http::validation::ValidAll;
use laravel_rust_wayfinder::Page;

use super::find_replace::{self, FindReplaceForm, Pattern};
use crate::http::handlers::ui::resource::list::{self, AfterDelete, Reorder, Selected, fresh_timestamp};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, Row, Table, TableFilter, TableQuery, TableTab, Variant, toast,
};
use crate::models::{AedProfile, Group, Playlist, User};
use crate::playlist::find_replace::{Options, Scope};
use crate::playlist::groups::{self as group_actions, groups};
use crate::proxy::stream_profile::StreamProfile;
use crate::support::php_date_format;
use crate::support::settings::GeneralSettings;
use laravel::lang;

/// Which groups a page lists: live (`/groups`) or VOD (`/vod-groups`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Live,
    Vod,
}

impl Kind {
    /// The groups' `type`.
    pub fn r#type(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Vod => "vod",
        }
    }

    pub fn path(self) -> &'static str {
        match self {
            Self::Live => "/groups",
            Self::Vod => "/vod-groups",
        }
    }

    /// The regex tester's samples and the saved patterns' target.
    fn target(self) -> &'static str {
        match self {
            Self::Live => "groups",
            Self::Vod => "vod_groups",
        }
    }

    fn vod(self) -> bool {
        self == Self::Vod
    }

    /// "live" or "VOD", as the actions' help words it.
    fn channels(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Vod => "VOD",
        }
    }
}

const SORTABLE: &[&str] = &[
    "sort_order",
    "enabled",
    "sports_only",
    "name_internal",
    "custom",
    "is_merged",
    "created_at",
    "updated_at",
];

#[derive(Page)]
#[page("groups/Index")]
pub struct Index {
    subheading: String,
    table: Table,
    /// Where the table's drag sort posts.
    reorder: String,
}

#[derive(Page)]
#[page("vod-groups/Index")]
pub struct VodIndex {
    subheading: String,
    table: Table,
    /// Where the table's drag sort posts.
    reorder: String,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct GroupQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    #[serde(rename = "activeTab")]
    active_tab: Option<String>,
    is_merged: Option<String>,
}

impl GroupQuery {
    fn table(&self) -> TableQuery {
        TableQuery {
            search: self.search.clone(),
            sort: self.sort.clone(),
            direction: self.direction,
            page: self.page,
        }
    }
}

/// The live groups.
pub async fn index(
    user: Authenticated<User>,
    Query(query): Query<GroupQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let table = table(Kind::Live, &user, &query).await?;
    Ok(Index {
        subheading: lang::get!("Manage live groups."),
        table,
        reorder: "/groups/reorder".to_owned(),
    }
    .render())
}

/// The VOD groups.
pub async fn vod_index(
    user: Authenticated<User>,
    Query(query): Query<GroupQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let table = table(Kind::Vod, &user, &query).await?;
    Ok(VodIndex {
        subheading: lang::get!("Manage VOD groups."),
        table,
        reorder: "/vod-groups/reorder".to_owned(),
    }
    .render())
}

/// The user's groups of `kind` (`getTableQuery()`).
fn owned(user: &User, kind: Kind) -> db::Builder<Group> {
    groups().filter(Group::user_id.eq(user.id) & Group::kind.eq(kind.r#type()))
}

/// The user's playlists, by name (the tabs, and the forms' playlist selects).
async fn playlists(user: &User) -> laravel::Result<Vec<Playlist>> {
    Playlist::query()
        .filter(Playlist::user_id.eq(user.id))
        .order_by(Playlist::name.asc())
        .get()
        .await
}

fn playlist_choices(playlists: &[Playlist]) -> Vec<(String, String)> {
    playlists
        .iter()
        .map(|playlist| (playlist.id.to_string(), playlist.name.clone()))
        .collect()
}

/// The table (`table()`), on its playlist's tab (`setupTabs()`).
async fn table(kind: Kind, user: &User, query: &GroupQuery) -> laravel::Result<Table> {
    let path = kind.path();
    let playlists = playlists(user).await?;
    let mut tabs = Vec::with_capacity(playlists.len());
    for playlist in &playlists {
        let count = owned(user, kind)
            .filter(Group::playlist_id.eq(playlist.id))
            .count()
            .await? as i64;
        tabs.push(TableTab::new(
            &playlist.id.to_string(),
            &playlist.name,
            None,
            Some(count),
        ));
    }
    let active_tab = query
        .active_tab
        .clone()
        .filter(|tab| tabs.iter().any(|offered| &offered.name == tab))
        .or_else(|| tabs.first().map(|tab| tab.name.clone()));

    let merged_filter = TableFilter::new(
        "is_merged",
        "Merged groups",
        vec![
            Choice::new("1", "Merged groups only"),
            Choice::new("0", "Exclude merged groups"),
        ],
        query.is_merged.clone(),
    );

    let mut records = owned(user, kind)
        .with((Group::playlist, Group::parent))
        .with_count(Group::children)
        .order_by(Group::sort_order.asc());
    records = match kind {
        Kind::Live => records.with_count((
            Group::live_channels,
            Group::enabled_live_channels,
            Group::descendant_live_channels,
            Group::enabled_descendant_live_channels,
        )),
        Kind::Vod => records.with_count((
            Group::vod_channels,
            Group::enabled_vod_channels,
            Group::descendant_vod_channels,
            Group::enabled_descendant_vod_channels,
        )),
    };
    if let Some(playlist_id) = active_tab.as_deref().and_then(|tab| tab.parse::<i64>().ok()) {
        records = records.filter(Group::playlist_id.eq(playlist_id));
    }
    match merged_filter.value.as_deref() {
        Some("1") => records = records.filter(Group::is_merged.eq(true)),
        Some("0") => records = records.filter(Group::is_merged.eq(false)),
        _ => {}
    }
    let mut page_query = query.table();
    if let Some(search) = page_query.search() {
        // The names, or the parent's (`parent.name`)
        let parents: Vec<i64> = owned(user, kind)
            .filter(col("name").contains(search))
            .pluck(Group::id)
            .await?;
        records = records.filter(db::any([
            col("name").contains(search),
            col("name_internal").contains(search),
            Group::parent_id.is_in(parents),
        ]));
        page_query.search = None;
    }
    // The name sorts by its default name, then itself; the counts by their relationships
    let channels_count = format!("{}_channels_count", kind.r#type());
    let sortable = [SORTABLE, &["name", channels_count.as_str(), "children_count"]].concat();
    let sort = page_query.sort(&sortable);
    if let Some(sort) = sort.as_ref().filter(|sort| !SORTABLE.contains(&sort.column.as_str())) {
        let asc = sort.direction == resource::Direction::Asc;
        records = records.unordered();
        records = match sort.column.as_str() {
            "name" => records
                .order_by(if asc {
                    Group::name_internal.asc()
                } else {
                    Group::name_internal.desc()
                })
                .order_by(if asc { Group::name.asc() } else { Group::name.desc() }),
            "children_count" => records.order_by(if asc {
                Group::children.count().asc()
            } else {
                Group::children.count().desc()
            }),
            _ => match (kind, asc) {
                (Kind::Live, true) => records.order_by(Group::live_channels.count().asc()),
                (Kind::Live, false) => records.order_by(Group::live_channels.count().desc()),
                (Kind::Vod, true) => records.order_by(Group::vod_channels.count().asc()),
                (Kind::Vod, false) => records.order_by(Group::vod_channels.count().desc()),
            },
        };
        page_query.sort = None;
    }
    let (records, plain_sort, pagination) = resource::paginate(records, &page_query, &[], SORTABLE, "id").await?;
    let sort = sort.or(plain_sort);

    // The row menu: the "Add to" actions, then the channel actions; a merged row draws its own
    // Manage Groups (its children picked)
    let profiles = StreamProfile::choices(user.id).await?;
    let mut menu = actions::row_actions(kind, user).await?;
    let extra = match kind {
        Kind::Live => actions::merge_actions(user).await?,
        Kind::Vod => vod::row_actions(),
    };
    menu.extend(row_menu(kind, &profiles, extra));
    let menu_names: Vec<String> = menu
        .iter()
        .map(|action| action.name.clone())
        .filter(|name| name != "manage_children")
        .collect();
    let mut manage_children = HashMap::new();
    for group in records.iter().filter(|group| group.is_merged) {
        manage_children.insert(group.id, actions::manage_children_action(kind, group).await?);
    }

    let settings = GeneralSettings::load().await?;
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    // The columns hold the editor's wall clock, which reads back as UTC
    let formatted = |at: Option<Timestamp>| {
        at.map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format))
    };
    let rows = records
        .iter()
        .map(|group| {
            let playlist = group.playlist.as_ref();
            let locked = !group.custom && playlist.is_some_and(|playlist| playlist.auto_sort_groups);
            let enables_all = playlist.is_some_and(|playlist| match kind {
                Kind::Live => playlist.enable_channels,
                Kind::Vod => playlist.enable_vod_channels,
            });
            let (total, enabled) = if group.is_merged {
                (
                    descendants_count(group, kind, false),
                    descendants_count(group, kind, true),
                )
            } else {
                match kind {
                    Kind::Live => (
                        group.live_channels.count() as i64,
                        group.enabled_live_channels.count() as i64,
                    ),
                    Kind::Vod => (
                        group.vod_channels.count() as i64,
                        group.enabled_vod_channels.count() as i64,
                    ),
                }
            };
            let mut offered: Vec<&str> = menu_names.iter().map(String::as_str).collect();
            offered.push("edit");
            if group.custom {
                offered.push("delete");
            }
            let managed = manage_children.get(&group.id);
            if managed.is_some() {
                offered.push("manage_children");
            }
            let mut row = Row::new(group.id.to_string())
                .cell("name", group.name.clone())
                .placeholder("name", group.name_internal.clone().unwrap_or_default())
                .cell("sort_order", group_actions::decimal(&group.sort_order).to_string())
                .placeholder("sort_order", lang::get!("Sort Order"))
                .cell("enabled", enables_all || group.enabled.unwrap_or(false))
                .cell("sports_only", group.sports_only)
                .cell("name_internal", group.name_internal.clone())
                .cell(&channels_count, total)
                .description(&channels_count, format!("Enabled: {enabled}"))
                .cell("custom", group.custom)
                .cell("is_merged", group.is_merged)
                .cell("parent", group.parent.as_ref().and_then(|parent| parent.name.clone()))
                .cell("children_count", group.is_merged.then(|| group.children.count()))
                .cell("created_at", formatted(group.created_at))
                .cell("updated_at", formatted(group.updated_at))
                .url("edit", format!("{path}/{}/edit", group.id))
                .actions(&offered)
                .action(move_action(kind, group));
            if kind == Kind::Live {
                row = row.value("failover_playlists", super::merge::failover_default());
            }
            if let Some((action, picked)) = managed {
                row = row.action(action.clone()).value("children", picked.clone());
            }
            if locked {
                row = row.disable("sort_order").unsortable();
            }
            if enables_all {
                row = row.disable("enabled");
            }
            if group.is_merged {
                row = row.disable("sports_only");
            }
            row
        })
        .collect();

    let playlist_choices = playlist_choices(&playlists);
    let mut columns = vec![
        Column::text_input("name", "Name", format!("{path}/{{key}}/cells"))
            .sortable()
            .toggleable(),
        Column::text_input("sort_order", "Sort Order", format!("{path}/{{key}}/cells"))
            .sortable()
            .toggleable()
            .tooltip("Group sort order"),
        Column::toggle("enabled", "Auto Enable", format!("{path}/{{key}}/flags"))
            .sortable()
            .toggleable()
            .tooltip("Auto enable newly added group channels"),
    ];
    if kind == Kind::Live {
        columns.push(
            Column::toggle("sports_only", "Sports Only", format!("{path}/{{key}}/flags"))
                .sortable()
                .toggleable()
                .tooltip("Hide from playlist outputs while keeping available for Sports matching and playback"),
        );
    }
    columns.extend([
        Column::text("name_internal", "Default name").sortable(),
        Column::text(
            &channels_count,
            match kind {
                Kind::Live => "Live Channels",
                Kind::Vod => "VOD Channels",
            },
        )
        .sortable()
        .toggleable(),
        Column::boolean("custom", "Custom").sortable().toggleable(),
        Column::boolean("is_merged", "Merged Group")
            .sortable()
            .toggleable()
            .tooltip("This group combines the groups merged into it."),
        Column::badge("parent", "Parent").toggleable(),
        Column::badge("children_count", "Children").sortable().toggleable(),
        Column::text("created_at", "Created at").sortable().hidden(),
        Column::text("updated_at", "Updated at").sortable().hidden(),
    ]);
    Ok(Table {
        tabs,
        active_tab,
        columns,
        rows,
        search: query.search.clone().filter(|search| !search.trim().is_empty()),
        searchable: true,
        sort,
        pagination,
        header_actions: header_actions(kind, user, &playlist_choices).await?,
        row_actions: vec![
            Action::group("actions", "Actions", menu).icon_only(),
            Action::visit("edit", "Edit", format!("{path}/{{key}}/edit"))
                .icon(Icon::Pencil)
                .icon_only(),
            Action::delete("delete", "Delete", format!("{path}/{{key}}"))
                .icon(Icon::Trash2)
                .icon_only()
                .variant(Variant::Destructive)
                .confirm(
                    "Delete group",
                    Some("Are you sure you would like to do this?"),
                    "Delete",
                ),
        ],
        bulk_actions: bulk_actions(kind, user, &profiles).await?,
        empty: "No groups".to_owned(),
        record_action: Some("edit".to_owned()),
        poll: None,
        select_all: None,
        filters: vec![merged_filter],
    })
}

/// A merged group's counts: its children's channels.
fn descendants_count(group: &Group, kind: Kind, enabled: bool) -> i64 {
    match (kind, enabled) {
        (Kind::Live, false) => group.descendant_live_channels.count() as i64,
        (Kind::Live, true) => group.enabled_descendant_live_channels.count() as i64,
        (Kind::Vod, false) => group.descendant_vod_channels.count() as i64,
        (Kind::Vod, true) => group.enabled_descendant_vod_channels.count() as i64,
    }
}

/// `getHeaderActions()`: New group, New Merged Group, and Find & Replace with its undo.
async fn header_actions(kind: Kind, user: &User, playlists: &[(String, String)]) -> laravel::Result<Vec<Action>> {
    let path = kind.path();
    let sort_order = || {
        Field::number("sort_order", "Sort Order", Some(0), None)
            .default("9999")
            .help("Enter a number to define the sort order (e.g., 1, 2, 3). Lower numbers appear first.")
    };
    let playlist = || {
        Field::select("playlist_id", "Playlist", playlists.to_vec())
            .help("Select the playlist you would like to add the group to.")
    };
    let mut create = Action::post("create", "New group", path)
        .icon(Icon::Plus)
        .variant(Variant::Default)
        .confirm("Create group", None, "Create")
        .field(Field::text("name", "Name"))
        .field(
            Field::toggle("enabled", "Auto Enable New Channels")
                .on()
                .help("Automatically enable newly added channels to this group."),
        )
        .field(playlist())
        .field(sort_order());
    if kind == Kind::Live {
        create = create.field(
            Field::select("aed_profile_id", "AED Profile (Advanced EPG Dummy)", AedProfile::choices(user.id).await?)
                .placeholder("None - use standard dummy EPG")
                .help("Channels in this group will use this profile to extract smart EPG data from their stream title. Individual channels can override this."),
        );
    }
    let merged = Action::post("create_merged", "New Merged Group", format!("{path}/merged"))
        .icon(Icon::LayoutGrid)
        .confirm("New Merged Group", None, "Create")
        .field(playlist())
        .field(Field::text("name", "Name").help("The group-title clients see for every channel in the merged groups."))
        .field(sort_order());
    let noun = match kind {
        Kind::Live => "live",
        Kind::Vod => "VOD",
    };
    let find = find_replace::header_action(
        user,
        kind.target(),
        &format!("{path}/find-replace"),
        &format!("Select what you would like to find and replace in your {noun} group names."),
        playlists,
        &[],
    )
    .await?;
    let reset = find_replace::header_reset_action(
        &format!("{path}/find-replace-reset"),
        "Reset group names back to their original imported values. This will undo any find & replace changes for the selected source.",
        playlists,
        &[],
    );
    Ok(vec![
        create.rules_from::<NewGroup>(),
        merged.rules_from::<NewGroup>(),
        Action::group("actions", "Actions", vec![find, reset]),
    ])
}

fn stream_profile_fields(action: Action, profiles: &[(String, String)], overwrite_help: &str) -> Action {
    action
        .field(Field::select("stream_profile_id", "Stream Profile", profiles.to_vec()).placeholder("None (clear profile)"))
        .field(Field::toggle("overwrite_existing", "Overwrite existing channel assignments").help(overwrite_help))
        .field(
            Field::toggle("apply_to_new_channels", "Apply to channels added later")
                .help("Save this profile on the group so future channels added to it inherit the assignment automatically. Disable to leave the saved group default unchanged."),
        )
}

fn recount_fields(action: Action) -> Action {
    action
        .field(Field::number("start", "Start Number", None, None).default("1"))
        .field(
            Field::toggle("active_only", "Active channels only").help(
                "When enabled, only active channels are renumbered; disabled channels keep their current numbers.",
            ),
        )
        .rules_from::<RecountForm>()
}

/// The row's menu (`recordActions()`'s `ActionGroup`).
/// `extra` follows the sorts: a live group's merge actions, a VOD group's metadata actions.
fn row_menu(kind: Kind, profiles: &[(String, String)], extra: Vec<Action>) -> Vec<Action> {
    let path = kind.path();
    let channels = kind.channels();
    let sort_options = [
        ("title", "Title (or override if set)"),
        ("name", "Name (or override if set)"),
        ("stream_id", "ID (or override if set)"),
        ("channel", "Channel No."),
    ];
    let mut menu = vec![
        Action::post("move", "Move Channels to Group", format!("{path}/{{key}}/move")).icon(Icon::ArrowLeftRight),
        stream_profile_fields(
            Action::post("stream_profile", "Set Stream Profile", format!("{path}/{{key}}/stream-profile"))
                .icon(Icon::Settings)
                .confirm(
                    "Set Stream Profile",
                    Some(&format!("Assign a stream profile to all {channels} channels in this group.")),
                    "Apply",
                ),
            profiles,
            &format!("When off, only channels without a stream profile will be updated. When on, all {channels} channels in this group will be overwritten."),
        ),
        recount_fields(
            Action::post("recount", "Renumber This Group", format!("{path}/{{key}}/recount"))
                .icon(Icon::Hash)
                .confirm(
                    "Renumber This Group",
                    Some("Renumber channels only in this group sequentially. Channel numbers will be assigned based on the current sort order of this group."),
                    "Confirm",
                ),
        ),
        Action::post("sort", "Sort Alpha", format!("{path}/{{key}}/sort"))
            .icon(Icon::ArrowDownAZ)
            .confirm(
                "Sort Alpha",
                Some("Sort all channels in this group alphabetically? This will update the sort order."),
                "Confirm",
            )
            .field(
                Field::select(
                    "column",
                    "Sort By",
                    sort_options
                        .iter()
                        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned())),
                )
                .default("title"),
            )
            .field(sort_direction("ASC", &[("ASC", "A to Z or 0 to 9"), ("DESC", "Z to A or 9 to 0")]))
            .rules_from::<SortForm>(),
    ];
    if kind == Kind::Vod {
        menu.push(release_date_sort(format!("{path}/{{key}}/sort-release-date")).confirm(
            "Sort by Release Date",
            Some("Sort all channels in this group by release date? This will update the sort order."),
            "Confirm",
        ));
    }
    menu.extend(extra);
    menu.extend([
        Action::post(
            "enable",
            "Enable group channels",
            format!("{path}/{{key}}/enable-channels"),
        )
        .icon(Icon::CircleCheck)
        .confirm(
            "Enable group channels",
            Some("Enable group channels now?"),
            "Yes, enable now",
        ),
        Action::post(
            "disable",
            "Disable group channels",
            format!("{path}/{{key}}/disable-channels"),
        )
        .icon(Icon::CircleX)
        .confirm(
            "Disable group channels",
            Some("Disable group channels now?"),
            "Yes, disable now",
        ),
    ]);
    menu
}

/// "Sort by Release Date" (VOD groups): its order.
fn release_date_sort(url: String) -> Action {
    Action::post("sort_release_date", "Sort by Release Date", url)
        .icon(Icon::CalendarDays)
        .field(sort_direction(
            "DESC",
            &[
                ("DESC", "Newest first (2026 to 1950)"),
                ("ASC", "Oldest first (1950 to 2026)"),
            ],
        ))
        .rules_from::<ReleaseSortForm>()
}

fn sort_direction(default: &str, options: &[(&str, &str)]) -> Field {
    Field::select(
        "sort",
        "Sort Order",
        options
            .iter()
            .map(|(value, label)| ((*value).to_owned(), (*label).to_owned())),
    )
    .default(default)
}

/// "Move Channels to Group" for one group: its playlist's other groups, searched.
fn move_action(kind: Kind, group: &Group) -> Action {
    let path = kind.path();
    Action::post("move", "Move Channels to Group", format!("{path}/{}/move", group.id))
        .icon(Icon::ArrowLeftRight)
        .confirm(
            "Move Channels to Group",
            Some("Move the group channels to the another group."),
            "Move now",
        )
        .field(
            Field::search_select(
                "group",
                "Group",
                format!("{path}/{}/move-targets", group.id),
                &[],
                BTreeMap::new(),
            )
            .single()
            .help("Select the group you would like to move the channels to."),
        )
        .rules_from::<MoveForm>()
}

/// `toolbarActions()`.
async fn bulk_actions(kind: Kind, user: &User, profiles: &[(String, String)]) -> laravel::Result<Vec<Action>> {
    let path = kind.path();
    let channels = kind.channels();
    let (mut actions, add_to_merged) = actions::bulk_actions(kind, user).await?;
    actions.extend([
        Action::post("move", "Move Channels to Group", format!("{path}/move"))
            .icon(Icon::ArrowLeftRight)
            .confirm("Move Channels to Group", Some("Move the group channels to the another group."), "Move now")
            .field(
                Field::search_select("group", "Group", format!("{path}/move-targets"), &[], BTreeMap::new())
                    .single()
                    .help("Select the group you would like to move the channels to."),
            )
            .rules_from::<MoveForm>(),
        add_to_merged,
        stream_profile_fields(
            Action::post("stream_profile", "Set Stream Profile", format!("{path}/stream-profile"))
                .icon(Icon::Settings)
                .confirm(
                    "Set Stream Profile",
                    Some(&format!("Assign a stream profile to all {channels} channels in the selected group(s).")),
                    "Apply",
                ),
            profiles,
            &format!("When off, only channels without a stream profile will be updated. When on, all {channels} channels in the selected groups will be overwritten."),
        ),
        Action::post("enable_channels", "Enable Group Channels", format!("{path}/enable-channels"))
            .icon(Icon::CircleCheck)
            .confirm("Enable Group Channels", Some("Enable the selected group(s) channels now?"), "Yes, enable now"),
        Action::post("disable_channels", "Disable Group Channels", format!("{path}/disable-channels"))
            .icon(Icon::CircleX)
            .confirm("Disable Group Channels", Some("Disable the selected group(s) channels now?"), "Yes, disable now"),
    ]);
    // A VOD group's sort and metadata actions follow its channel switches
    if kind == Kind::Vod {
        actions.push(release_date_sort(format!("{path}/sort-release-date")).confirm(
            "Sort by Release Date",
            Some("Sort all channels in the selected groups by release date? This will update the sort order."),
            "Confirm",
        ));
        actions.extend(vod::bulk_actions());
    }
    actions.extend([
        Action::post("enable_groups", "Enable Groups", format!("{path}/enable"))
            .icon(Icon::CircleCheck)
            .confirm("Enable Groups", Some("Enable the selected group(s) now?"), "Yes, enable now"),
        Action::post("disable_groups", "Disable Groups", format!("{path}/disable"))
            .icon(Icon::CircleX)
            .confirm("Disable Groups", Some("Disable the selected group(s) now?"), "Yes, disable now"),
        recount_fields(
            Action::post("recount", "Renumber Selected Groups", format!("{path}/recount"))
                .icon(Icon::Hash)
                .confirm(
                    "Renumber Selected Groups",
                    Some("Renumber channels across the selected groups. Groups are processed by sort order, then name, then id, while channels in each group are processed by sort."),
                    "Confirm",
                ),
        ),
    ]);
    actions.push(
        find_replace::bulk_action(
            user,
            kind.target(),
            &format!("{path}/find-replace"),
            "Select what you would like to find and replace in the selected group names.",
            &[],
        )
        .await?,
    );
    actions.push(find_replace::bulk_reset_action(
        &format!("{path}/find-replace-reset"),
        "Reset group names back to their original imported values? This will undo any find & replace changes.",
        &[],
    ));
    Ok(actions)
}

/// The user's group of `kind`.
pub(super) async fn find(user: &User, kind: Kind, id: i64) -> laravel::Result<Group> {
    owned(user, kind).filter(Group::id.eq(id)).first().await?.or_abort(404)
}

/// The user's selected groups of `kind`.
async fn selected(user: &User, kind: Kind, keys: &[String]) -> laravel::Result<Vec<Group>> {
    let ids: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    owned(user, kind).filter(Group::id.is_in(ids)).get().await
}

fn ids(groups: &[Group]) -> Vec<i64> {
    groups.iter().map(|group| group.id).collect()
}

/// A new group: custom (`CreateAction`), or merged (`createMergedGroupAction()`).
#[laravel::input]
#[validate(anyone)]
pub struct NewGroup {
    #[validate(required, max_length(255), label = "Name")]
    name: String,
    #[serde(default)]
    enabled: Option<bool>,
    #[validate(required, label = "Playlist")]
    playlist_id: String,
    #[validate(min_value(0), label = "Sort Order")]
    sort_order: Option<i64>,
    aed_profile_id: Option<String>,
}

impl NewGroup {
    async fn playlist(&self, user: &User) -> laravel::Result<Playlist> {
        let id: i64 = self.playlist_id.parse().map_err(|_| laravel::abort(404))?;
        Playlist::query()
            .filter(Playlist::id.eq(id) & Playlist::user_id.eq(user.id))
            .first()
            .await?
            .or_abort(404)
    }

    fn sort_order(&self) -> i64 {
        self.sort_order.unwrap_or(9999)
    }
}

async fn create(kind: Kind, user: &User, input: &NewGroup, merged: bool) -> laravel::Result<i64> {
    let playlist = input.playlist(user).await?;
    let aed_profile_id = if merged {
        None
    } else {
        input.aed_profile_id.as_deref().and_then(|id| id.parse::<i64>().ok())
    };
    if let Some(id) = aed_profile_id {
        // `relationship('aedProfile', modifyQueryUsing: user_id)`: only the user's own
        laravel::abort_unless(AedProfile::owned_by(id, user.id).await?, 404)?;
    }
    let now = fresh_timestamp().await?;
    let group = laravel::model::create!(Group {
        name: Some(input.name.clone()),
        name_internal: merged.then(|| input.name.clone()),
        user_id: Some(user.id),
        playlist_id: Some(playlist.id),
        kind: Some(kind.r#type().to_owned()),
        enabled: Some(!merged && input.enabled.unwrap_or(false)),
        custom: true,
        is_merged: merged,
        sort_order: laravel::numeric::Decimal::from(input.sort_order()),
        aed_profile_id,
        created_at: Some(now),
        updated_at: Some(now),
    })
    .await?;
    Ok(group.id)
}

/// "New group": a custom group, then its edit page.
pub async fn store(user: Authenticated<User>, Valid(input): Valid<NewGroup>) -> laravel::Result<Redirect> {
    store_kind(Kind::Live, &user, &input).await
}

pub async fn vod_store(user: Authenticated<User>, Valid(input): Valid<NewGroup>) -> laravel::Result<Redirect> {
    store_kind(Kind::Vod, &user, &input).await
}

async fn store_kind(kind: Kind, user: &User, input: &NewGroup) -> laravel::Result<Redirect> {
    let id = create(kind, user, input, false).await?;
    toast(
        "success",
        "Group created",
        Some(&lang::get!(
            "You can now assign channels to this group from the Channels section."
        )),
    )?;
    Ok(Redirect::to(format!("{}/{id}/edit", kind.path())))
}

/// "New Merged Group": a group others are merged into, then its edit page.
pub async fn store_merged(user: Authenticated<User>, Valid(input): Valid<NewGroup>) -> laravel::Result<Redirect> {
    store_merged_kind(Kind::Live, &user, &input).await
}

pub async fn vod_store_merged(user: Authenticated<User>, Valid(input): Valid<NewGroup>) -> laravel::Result<Redirect> {
    store_merged_kind(Kind::Vod, &user, &input).await
}

async fn store_merged_kind(kind: Kind, user: &User, input: &NewGroup) -> laravel::Result<Redirect> {
    let id = create(kind, user, input, true).await?;
    toast(
        "success",
        "Merged group created",
        Some(&lang::get!(
            r#"Use "Manage Groups" on its row to merge groups into it."#
        )),
    )?;
    Ok(Redirect::to(format!("{}/{id}/edit", kind.path())))
}

/// The name and sort order cells (`TextInputColumn`s).
#[laravel::input]
#[validate(anyone)]
pub struct Cells {
    #[validate(max_length(255), label = "Name")]
    name: Sometimes<Option<String>>,
    sort_order: Sometimes<Option<String>>,
}

pub async fn cells(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Cells>,
) -> laravel::Result<Redirect> {
    save_cells(Kind::Live, &user, id, input).await
}

pub async fn vod_cells(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Cells>,
) -> laravel::Result<Redirect> {
    save_cells(Kind::Vod, &user, id, input).await
}

async fn save_cells(kind: Kind, user: &User, id: i64, input: Cells) -> laravel::Result<Redirect> {
    let group = find(user, kind, id).await?;
    let mut values = db::Values::new();
    let mut dirty = false;
    let mut changes = crate::playlist::groups::Changes::default();
    if let Sometimes::Present(name) = input.name {
        // `RestoresProviderNameWhenCleared`: a cleared name goes back to the provider's
        let name = name
            .filter(|name| !name.trim().is_empty())
            .or_else(|| group.name_internal.clone().filter(|name| !name.is_empty()))
            .or_else(|| group.name.clone());
        if name != group.name {
            values = values.set("name", name.clone());
            changes.name = Some(name);
            dirty = true;
        }
    }
    if let Sometimes::Present(order) = input.sort_order {
        laravel::abort_if(!group.custom && sort_locked(&group).await?, 403)?;
        // `rules(['min:0'])`
        let order = match order.as_deref().map(str::trim).filter(|order| !order.is_empty()) {
            None => 0,
            Some(order) => match order.parse::<i64>() {
                Ok(order) if order >= 0 => order,
                _ => {
                    laravel::validation::invalid!(sort_order => lang::get!("The :attribute field must be at least :min.", attribute = lang::get!("Sort Order"), min = 0))
                }
            },
        };
        if group_actions::decimal(&group.sort_order) != order as f64 {
            values = values.set("sort_order", order);
            dirty = true;
        }
    }
    if dirty {
        let now = fresh_timestamp().await?;
        groups()
            .filter(Group::id.eq(group.id))
            .update_values(values.set("updated_at", now))
            .await?;
        crate::playlist::groups::updated(&group, changes, now).await?;
    }
    Ok(Redirect::back())
}

/// `isSortOrderLockedToProvider()` for a provider group: its playlist's Group Auto Sort.
async fn sort_locked(group: &Group) -> laravel::Result<bool> {
    let Some(playlist_id) = group.playlist_id else {
        return Ok(false);
    };
    Ok(Playlist::query()
        .filter(Playlist::id.eq(playlist_id))
        .value(Playlist::auto_sort_groups)
        .await?
        .unwrap_or(false))
}

pub async fn reorder(user: Authenticated<User>, Valid(input): Valid<Reorder>) -> laravel::Result<Redirect> {
    reorder_kind(Kind::Live, &user, &input).await
}

pub async fn vod_reorder(user: Authenticated<User>, Valid(input): Valid<Reorder>) -> laravel::Result<Redirect> {
    reorder_kind(Kind::Vod, &user, &input).await
}

/// The drag sort (`reorderable('sort_order')`): the dragged page among its playlist's groups of
/// the kind that the next sync won't renumber (`sortOrderUnlocked()`), each taking a sort order
/// those groups held, so the provider's groups keep theirs.
async fn reorder_kind(kind: Kind, user: &User, input: &Reorder) -> laravel::Result<Redirect> {
    let keys = input.keys();
    let Some(first) = keys.first() else {
        return Ok(Redirect::back());
    };
    let group = find(user, kind, *first).await?;
    let Some(playlist_id) = group.playlist_id else {
        return Ok(Redirect::back());
    };
    let mut records = owned(user, kind).filter(Group::playlist_id.eq(playlist_id));
    if sort_locked(&group).await? {
        records = records.filter(Group::custom.eq(true));
    }
    let all: Vec<(i64, Option<f64>)> = records
        .order_by(Group::sort_order.asc())
        .order_by(Group::id.asc())
        .get()
        .await?
        .iter()
        .map(|group| (group.id, Some(group_actions::decimal(&group.sort_order))))
        .collect();
    list::reorder_slots("groups", "sort_order", &all, &keys).await?;
    Ok(Redirect::back())
}

/// The Auto Enable and Sports Only switches.
#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enabled: Option<bool>,
    sports_only: Option<bool>,
}

pub async fn flags(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    save_flags(Kind::Live, &user, id, input).await
}

pub async fn vod_flags(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    save_flags(Kind::Vod, &user, id, input).await
}

async fn save_flags(kind: Kind, user: &User, id: i64, input: Flags) -> laravel::Result<Redirect> {
    let group = find(user, kind, id).await?;
    let mut values = db::Values::new();
    let mut dirty = false;
    if let Some(enabled) = input.enabled.filter(|enabled| Some(*enabled) != group.enabled) {
        values = values.set("enabled", enabled);
        dirty = true;
    }
    if kind == Kind::Live
        && !group.is_merged
        && let Some(sports_only) = input
            .sports_only
            .filter(|sports_only| *sports_only != group.sports_only)
    {
        values = values.set("sports_only", sports_only);
        dirty = true;
    }
    if dirty {
        groups()
            .filter(Group::id.eq(group.id))
            .update_values(values.set("updated_at", fresh_timestamp().await?))
            .await?;
    }
    Ok(Redirect::back())
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct TargetSearch {
    search: Option<String>,
}

/// The groups the channels may move to: the user's non-merged groups of `kind`, on `playlist`
/// when it's one group's (labeled by name), else on any (labeled "name (playlist)").
async fn targets(
    kind: Kind,
    user: &User,
    playlist_id: Option<i64>,
    search: Option<&str>,
) -> laravel::Result<Vec<Choice>> {
    let mut query = owned(user, kind)
        .filter(Group::is_merged.eq(false))
        .with(Group::playlist)
        .order_by(Group::name.asc())
        .limit(50);
    if let Some(playlist_id) = playlist_id {
        query = query.filter(Group::playlist_id.eq(playlist_id));
    }
    if let Some(search) = search.map(str::trim).filter(|search| !search.is_empty()) {
        query = query.filter(col("name").contains(search));
    }
    Ok(query
        .get()
        .await?
        .into_iter()
        .map(|group| {
            let name = group.name.clone().unwrap_or_default();
            let label = match (playlist_id, group.playlist.as_ref()) {
                (None, Some(playlist)) => format!("{name} ({})", playlist.name),
                _ => name,
            };
            Choice::new(&group.id.to_string(), &label)
        })
        .collect())
}

pub async fn move_targets(
    user: Authenticated<User>,
    Query(query): Query<TargetSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    Ok(Json(targets(Kind::Live, &user, None, query.search.as_deref()).await?))
}

pub async fn vod_move_targets(
    user: Authenticated<User>,
    Query(query): Query<TargetSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    Ok(Json(targets(Kind::Vod, &user, None, query.search.as_deref()).await?))
}

pub async fn group_move_targets(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<TargetSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let group = find(&user, Kind::Live, id).await?;
    Ok(Json(
        targets(
            Kind::Live,
            &user,
            group.playlist_id.or(Some(0)),
            query.search.as_deref(),
        )
        .await?,
    ))
}

pub async fn vod_group_move_targets(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<TargetSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let group = find(&user, Kind::Vod, id).await?;
    Ok(Json(
        targets(Kind::Vod, &user, group.playlist_id.or(Some(0)), query.search.as_deref()).await?,
    ))
}

/// What "Move Channels to Group" posts.
#[laravel::input]
#[validate(anyone)]
pub struct MoveForm {
    #[serde(default)]
    keys: Vec<String>,
    #[validate(required, min_items(1), label = "Group")]
    group: Vec<String>,
}

async fn move_to(kind: Kind, user: &User, sources: Vec<Group>, input: &MoveForm) -> laravel::Result<Redirect> {
    let target_id: i64 = input.group[0].parse().map_err(|_| laravel::abort(404))?;
    let target = owned(user, kind)
        .filter(Group::id.eq(target_id) & Group::is_merged.eq(false))
        .first()
        .await?
        .or_abort(404)?;
    let skipped = group_actions::move_group_channels(&sources, &target, fresh_timestamp().await?).await?;
    for group in skipped {
        // `moveChannels()`'s warning, worded as PHP's
        toast(
            "warning",
            "Warning",
            Some(&format!(
                r#"Cannot move "{}" to "{}" as they belong to different playlists."#,
                target.name.clone().unwrap_or_default(),
                group.name.clone().unwrap_or_default()
            )),
        )?;
    }
    toast(
        "success",
        "Channels moved to group",
        Some(&lang::get!("The group channels have been moved to the chosen group.")),
    )?;
    Ok(Redirect::back())
}

pub async fn move_group(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<MoveForm>,
) -> laravel::Result<Redirect> {
    let group = find(&user, Kind::Live, id).await?;
    move_to(Kind::Live, &user, vec![group], &input).await
}

pub async fn vod_move_group(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<MoveForm>,
) -> laravel::Result<Redirect> {
    let group = find(&user, Kind::Vod, id).await?;
    move_to(Kind::Vod, &user, vec![group], &input).await
}

pub async fn move_selected(user: Authenticated<User>, Valid(input): Valid<MoveForm>) -> laravel::Result<Redirect> {
    let groups = selected(&user, Kind::Live, &input.keys).await?;
    move_to(Kind::Live, &user, groups, &input).await
}

pub async fn vod_move_selected(user: Authenticated<User>, Valid(input): Valid<MoveForm>) -> laravel::Result<Redirect> {
    let groups = selected(&user, Kind::Vod, &input.keys).await?;
    move_to(Kind::Vod, &user, groups, &input).await
}

/// What "Set Stream Profile" posts.
#[laravel::input]
#[validate(anyone)]
pub struct StreamProfileForm {
    #[serde(default)]
    keys: Vec<String>,
    stream_profile_id: Option<String>,
    #[serde(default)]
    overwrite_existing: bool,
    #[serde(default)]
    apply_to_new_channels: bool,
}

async fn stream_profile_for(
    kind: Kind,
    user: &User,
    groups: &[Group],
    input: &StreamProfileForm,
) -> laravel::Result<Redirect> {
    let profile = input.stream_profile_id.as_deref().and_then(|id| id.parse::<i64>().ok());
    if let Some(profile) = profile {
        StreamProfile::owned(profile, user.id).await?.or_abort(404)?;
    }
    let updated = group_actions::assign_stream_profile(
        &ids(groups),
        profile,
        input.overwrite_existing,
        input.apply_to_new_channels,
        kind.vod(),
        fresh_timestamp().await?,
    )
    .await?;
    let body = lang::choice!(updated as i64, ":count channel updated", ":count channels updated");
    toast("success", "Stream profile updated", Some(&body))?;
    Ok(Redirect::back())
}

pub async fn stream_profile(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<StreamProfileForm>,
) -> laravel::Result<Redirect> {
    let group = find(&user, Kind::Live, id).await?;
    stream_profile_for(Kind::Live, &user, &[group], &input).await
}

pub async fn vod_stream_profile(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<StreamProfileForm>,
) -> laravel::Result<Redirect> {
    let group = find(&user, Kind::Vod, id).await?;
    stream_profile_for(Kind::Vod, &user, &[group], &input).await
}

pub async fn stream_profile_selected(
    user: Authenticated<User>,
    Valid(input): Valid<StreamProfileForm>,
) -> laravel::Result<Redirect> {
    let groups = selected(&user, Kind::Live, &input.keys).await?;
    stream_profile_for(Kind::Live, &user, &groups, &input).await
}

pub async fn vod_stream_profile_selected(
    user: Authenticated<User>,
    Valid(input): Valid<StreamProfileForm>,
) -> laravel::Result<Redirect> {
    let groups = selected(&user, Kind::Vod, &input.keys).await?;
    stream_profile_for(Kind::Vod, &user, &groups, &input).await
}

/// What "Renumber" posts.
#[laravel::input]
#[validate(anyone)]
pub struct RecountForm {
    #[serde(default)]
    keys: Vec<String>,
    #[validate(required, label = "Start Number")]
    start: i64,
    #[serde(default)]
    active_only: bool,
}

impl RecountForm {
    fn start(&self) -> i64 {
        self.start
    }
}

pub async fn recount(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<RecountForm>,
) -> laravel::Result<Redirect> {
    recount_groups(Kind::Live, &user, Some(id), &input).await
}

pub async fn vod_recount(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<RecountForm>,
) -> laravel::Result<Redirect> {
    recount_groups(Kind::Vod, &user, Some(id), &input).await
}

pub async fn recount_selected(
    user: Authenticated<User>,
    Valid(input): Valid<RecountForm>,
) -> laravel::Result<Redirect> {
    recount_groups(Kind::Live, &user, None, &input).await
}

pub async fn vod_recount_selected(
    user: Authenticated<User>,
    Valid(input): Valid<RecountForm>,
) -> laravel::Result<Redirect> {
    recount_groups(Kind::Vod, &user, None, &input).await
}

async fn recount_groups(kind: Kind, user: &User, id: Option<i64>, input: &RecountForm) -> laravel::Result<Redirect> {
    let groups = match id {
        Some(id) => vec![find(user, kind, id).await?],
        None => selected(user, kind, &input.keys).await?,
    };
    group_actions::recount(groups, input.start(), input.active_only).await?;
    let body = if id.is_some() {
        "The channels in this group have been renumbered."
    } else {
        "The channels in the selected groups have been renumbered sequentially."
    };
    toast("success", "Channels Renumbered", Some(&lang::get!(body)))?;
    Ok(Redirect::back())
}

/// What "Sort Alpha" and "Sort by Release Date" post.
#[laravel::input]
#[validate(anyone)]
pub struct SortForm {
    #[serde(default)]
    keys: Vec<String>,
    #[validate(
        required,
        one_of(["title", "name", "stream_id", "channel", "release_date"]),
        label = "Sort By"
    )]
    column: String,
    #[validate(required, one_of(["ASC", "DESC"]), label = "Sort Order")]
    sort: String,
}

pub async fn sort(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<SortForm>,
) -> laravel::Result<Redirect> {
    sort_groups(Kind::Live, &user, Some(id), &input).await
}

pub async fn vod_sort(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<SortForm>,
) -> laravel::Result<Redirect> {
    sort_groups(Kind::Vod, &user, Some(id), &input).await
}

/// What "Sort by Release Date" posts.
#[laravel::input]
#[validate(anyone)]
pub struct ReleaseSortForm {
    #[serde(default)]
    keys: Vec<String>,
    #[validate(required, one_of(["ASC", "DESC"]), label = "Sort Order")]
    sort: String,
}

impl ReleaseSortForm {
    fn sort(self) -> SortForm {
        SortForm {
            keys: self.keys,
            column: "release_date".to_owned(),
            sort: self.sort,
        }
    }
}

pub async fn vod_sort_release_date(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ReleaseSortForm>,
) -> laravel::Result<Redirect> {
    sort_groups(Kind::Vod, &user, Some(id), &input.sort()).await
}

pub async fn vod_sort_release_date_selected(
    user: Authenticated<User>,
    Valid(input): Valid<ReleaseSortForm>,
) -> laravel::Result<Redirect> {
    sort_groups(Kind::Vod, &user, None, &input.sort()).await
}

async fn sort_groups(kind: Kind, user: &User, id: Option<i64>, input: &SortForm) -> laravel::Result<Redirect> {
    let groups = match id {
        Some(id) => vec![find(user, kind, id).await?],
        None => selected(user, kind, &input.keys).await?,
    };
    group_actions::sort(&groups, &input.sort, &input.column).await?;
    let (title, body) = match (input.column.as_str(), id.is_some()) {
        ("release_date", true) => (
            "Channels Sorted by Release Date",
            "The channels in this group have been sorted by release date.",
        ),
        ("release_date", false) => (
            "Channels Sorted by Release Date",
            "The channels in the selected groups have been sorted by release date.",
        ),
        _ => (
            "Channels Sorted",
            "The channels in this group have been sorted alphabetically.",
        ),
    };
    toast("success", title, Some(&lang::get!(body)))?;
    Ok(Redirect::back())
}

async fn channels_enabled(kind: Kind, groups: Vec<Group>, enabled: bool, bulk: bool) -> laravel::Result<Redirect> {
    group_actions::set_channels_enabled(&groups, enabled, fresh_timestamp().await?).await?;
    let (title, body) = match (enabled, bulk, kind) {
        (true, false, _) => ("Group channels enabled", "The group channels have been enabled."),
        (false, false, Kind::Live) => ("Group channels disabled", "The groups channels have been disabled."),
        (false, false, Kind::Vod) => ("Group channels disabled", "The group channels have been disabled."),
        (true, true, _) => (
            "Selected group channels enabled",
            "The selected group channels have been enabled.",
        ),
        (false, true, Kind::Live) => (
            "Selected group channels disabled",
            "The selected groups channels have been disabled.",
        ),
        (false, true, Kind::Vod) => (
            "Selected group channels disabled",
            "The selected group channels have been disabled.",
        ),
    };
    toast("success", title, Some(&lang::get!(body)))?;
    Ok(Redirect::back())
}

pub async fn enable_channels(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let group = find(&user, Kind::Live, id).await?;
    channels_enabled(Kind::Live, vec![group], true, false).await
}

pub async fn disable_channels(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let group = find(&user, Kind::Live, id).await?;
    channels_enabled(Kind::Live, vec![group], false, false).await
}

pub async fn vod_enable_channels(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let group = find(&user, Kind::Vod, id).await?;
    channels_enabled(Kind::Vod, vec![group], true, false).await
}

pub async fn vod_disable_channels(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let group = find(&user, Kind::Vod, id).await?;
    channels_enabled(Kind::Vod, vec![group], false, false).await
}

pub async fn enable_channels_selected(
    user: Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let groups = selected(&user, Kind::Live, &input.keys).await?;
    channels_enabled(Kind::Live, groups, true, true).await
}

pub async fn disable_channels_selected(
    user: Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let groups = selected(&user, Kind::Live, &input.keys).await?;
    channels_enabled(Kind::Live, groups, false, true).await
}

pub async fn vod_enable_channels_selected(
    user: Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let groups = selected(&user, Kind::Vod, &input.keys).await?;
    channels_enabled(Kind::Vod, groups, true, true).await
}

pub async fn vod_disable_channels_selected(
    user: Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let groups = selected(&user, Kind::Vod, &input.keys).await?;
    channels_enabled(Kind::Vod, groups, false, true).await
}

async fn groups_enabled(kind: Kind, user: &User, keys: &[String], enabled: bool) -> laravel::Result<Redirect> {
    let groups = selected(user, kind, keys).await?;
    group_actions::set_enabled(&ids(&groups), enabled, fresh_timestamp().await?).await?;
    let (title, body) = if enabled {
        ("Selected groups enabled", "The selected groups have been enabled.")
    } else {
        ("Selected groups disabled", "The selected groups have been disabled.")
    };
    toast("success", title, Some(&lang::get!(body)))?;
    Ok(Redirect::back())
}

pub async fn enable_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    groups_enabled(Kind::Live, &user, &input.keys, true).await
}

pub async fn disable_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    groups_enabled(Kind::Live, &user, &input.keys, false).await
}

pub async fn vod_enable_selected(
    user: Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    groups_enabled(Kind::Vod, &user, &input.keys, true).await
}

pub async fn vod_disable_selected(
    user: Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    groups_enabled(Kind::Vod, &user, &input.keys, false).await
}

/// "Delete" (custom groups only): removed for good (`forceDelete()`), and dropped from its
/// playlist's auto-sync rules.
async fn destroy_kind(kind: Kind, user: &User, id: i64, after: AfterDelete) -> laravel::Result<Redirect> {
    let group = find(user, kind, id).await?;
    laravel::abort_unless(group.custom, 403)?;
    Group::query().filter(Group::id.eq(group.id)).delete().await?;
    if let Some(playlist_id) = group.playlist_id
        && let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await?
    {
        let rules = match kind {
            Kind::Live => "live_groups",
            Kind::Vod => "vod_groups",
        };
        crate::playlist::import::editor::prune_auto_sync_group_ids(
            playlist.id,
            playlist.auto_sync_to_custom_config.as_ref(),
            &[group.id],
            rules,
        )
        .await?;
    }
    toast("success", "Deleted", None)?;
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to(kind.path()),
        _ => Redirect::back(),
    })
}

pub async fn destroy(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<AfterDelete>,
) -> laravel::Result<Redirect> {
    destroy_kind(Kind::Live, &user, id, after).await
}

pub async fn vod_destroy(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<AfterDelete>,
) -> laravel::Result<Redirect> {
    destroy_kind(Kind::Vod, &user, id, after).await
}

/// "Find & Replace" on group names: the selected groups, or a playlist's (or every) group of
/// `kind`.
async fn find_replace_kind(
    kind: Kind,
    user: &User,
    input: &FindReplaceForm,
    pattern: Option<&Pattern>,
) -> laravel::Result<Redirect> {
    let reset = pattern.is_none();
    let (use_regex, find, replace_with) = Pattern::parts(pattern);
    let mut scope = Scope {
        user_id: Some(user.id),
        ..Scope::default()
    };
    if input.keys.is_empty() {
        scope.playlist_id = input.playlist_id(user).await?;
        scope.group_type = Some(kind.r#type().to_owned());
    } else {
        scope.ids = Some(ids(&selected(user, kind, &input.keys).await?));
    }
    let job = if reset {
        "GroupFindAndReplaceReset"
    } else {
        "GroupFindAndReplace"
    };
    find_replace::queue(
        user,
        job,
        Options {
            target: "groups".to_owned(),
            reset,
            column: None,
            use_regex,
            find_replace: find,
            replace_with,
            scope,
        },
    )
    .await?;
    if reset {
        find_replace::reset_started()?;
    } else {
        find_replace::started()?;
    }
    Ok(Redirect::back())
}

pub async fn find_replace(
    user: Authenticated<User>,
    ValidAll((input, pattern), _): ValidAll<(FindReplaceForm, Pattern)>,
) -> laravel::Result<Redirect> {
    find_replace_kind(Kind::Live, &user, &input, Some(&pattern)).await
}

pub async fn find_replace_reset(
    user: Authenticated<User>,
    Valid(input): Valid<FindReplaceForm>,
) -> laravel::Result<Redirect> {
    find_replace_kind(Kind::Live, &user, &input, None).await
}

pub async fn vod_find_replace(
    user: Authenticated<User>,
    ValidAll((input, pattern), _): ValidAll<(FindReplaceForm, Pattern)>,
) -> laravel::Result<Redirect> {
    find_replace_kind(Kind::Vod, &user, &input, Some(&pattern)).await
}

pub async fn vod_find_replace_reset(
    user: Authenticated<User>,
    Valid(input): Valid<FindReplaceForm>,
) -> laravel::Result<Redirect> {
    find_replace_kind(Kind::Vod, &user, &input, None).await
}
