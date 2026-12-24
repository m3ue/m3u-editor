//! VOD and Series Dynamic Groups (`VodDynamicGroupResource`, `SeriesDynamicGroupResource`):
//! the playlists' Dynamic Groups (TMDB) rules as their materialized groups, one tab per
//! playlist, with their members' counts and the deletes. The create and edit form, which writes
//! the rule into its playlist's `dynamic_groups_config`, is in `form`; the group's page (the
//! shared `DynamicGroupResource` view) in `view`.

mod form;
mod view;

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel_rust_wayfinder::Page;
use serde_json::{Map, Value, json};

use crate::http::handlers::ui::playlists::sources::dynamic_groups as rules;
use crate::http::handlers::ui::resource::list::since;
use crate::http::handlers::ui::resource::{self, Action, Column, Icon, Row, Table, TableTab, Variant, toast};
use crate::models::{DynamicGroup, Playlist, User};
use crate::support::json as php_json;
use crate::support::settings::GeneralSettings;
use laravel::lang;

/// The Dynamic Groups' pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/vod-dynamic-groups", vod_index);
    route.post("/vod-dynamic-groups", form::store_vod);
    route.get("/vod-dynamic-groups/create", form::create_vod);
    route.get("/series-dynamic-groups", series_index);
    route.post("/series-dynamic-groups", form::store_series);
    route.get("/series-dynamic-groups/create", form::create_series);
    route.get("/dynamic-groups/{record}", view::show);
    route.get("/dynamic-groups/{record}/edit", form::edit);
    route.put("/dynamic-groups/{record}", form::update);
    route.delete("/dynamic-groups/{record}", destroy);
}

/// The content type a listing shows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Vod,
    Series,
}

impl Kind {
    pub(super) fn of(kind: &str) -> Self {
        if kind == "series" { Self::Series } else { Self::Vod }
    }

    pub(super) fn r#type(self) -> &'static str {
        match self {
            Self::Vod => "vod",
            Self::Series => "series",
        }
    }

    /// The listing's path.
    pub(super) fn path(self) -> &'static str {
        match self {
            Self::Vod => "/vod-dynamic-groups",
            Self::Series => "/series-dynamic-groups",
        }
    }

    /// The members' morph type in `dynamic_group_items`.
    pub(super) fn item_type(self) -> &'static str {
        match self {
            Self::Vod => "App\\Models\\Channel",
            Self::Series => "App\\Models\\Series",
        }
    }
}

/// A listing.
#[derive(Page)]
#[page("dynamic-groups/Index")]
pub struct Index {
    title: String,
    subheading: String,
    table: Table,
}

/// `getEloquentQuery()`: the groups of a type, every user's for an admin, else the user's own.
pub(super) fn visible(user: &User, kind: Option<Kind>) -> db::Builder<DynamicGroup> {
    let mut query = DynamicGroup::query();
    if let Some(kind) = kind {
        query = query.filter(DynamicGroup::kind.eq(kind.r#type()));
    }
    if !user.is_admin {
        query = query.filter(DynamicGroup::user_id.eq(user.id));
    }
    query
}

/// A group the user may see.
pub(super) async fn find(user: &User, id: i64) -> laravel::Result<DynamicGroup> {
    visible(user, None).find(id).await?.or_abort(404)
}

/// `shouldRegisterNavigation()`: the feature is on and TMDB is configured.
pub(in crate::http::handlers::ui) async fn available() -> laravel::Result<bool> {
    let settings = GeneralSettings::load().await?;
    Ok(rules::enabled() && crate::media::on_demand::tmdb_config(&settings).is_some())
}

/// The rules of a playlist's `dynamic_groups_config`, in order.
pub(super) async fn config(playlist_id: i64) -> laravel::Result<Vec<Map<String, Value>>> {
    let playlist = Playlist::query().find(playlist_id).await?;
    Ok(playlist.as_ref().map(rules::stored_rules).unwrap_or_default())
}

/// `ruleIndexFor()`: where the group's rule is in its playlist's config, if it's still there.
pub(super) fn rule_index(group: &DynamicGroup, config: &[Map<String, Value>]) -> Option<usize> {
    config
        .iter()
        .position(|rule| crate::media::dynamic_groups::identity(rule) == owned_identity(group))
}

fn owned_identity(group: &DynamicGroup) -> (String, String, String) {
    let (kind, source, name) = group.identity();
    (kind.to_owned(), source.to_owned(), name.to_owned())
}

/// `sourceLabelFor()`: a source's label.
pub(super) fn source_label(kind: &str, source: &str) -> String {
    rules::sources(kind)
        .iter()
        .find(|(value, _)| *value == source)
        .map_or_else(|| source.to_owned(), |(_, label)| lang::get!(label))
}

/// The table's query.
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
}

pub async fn vod_index(user: Authenticated<User>, query: Query<GroupQuery>) -> laravel::Result<laravel::inertia::Page> {
    index(Kind::Vod, user, query).await
}

pub async fn series_index(
    user: Authenticated<User>,
    query: Query<GroupQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    index(Kind::Series, user, query).await
}

#[derive(db::FromRow)]
struct PlaylistCount {
    playlist_id: i64,
    total: i64,
}

async fn index(
    kind: Kind,
    Authenticated(user): Authenticated<User>,
    Query(query): Query<GroupQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let caching = crate::proxy::cached::is_enabled(&settings);

    // `getTabs()`: All Playlists, then each playlist with a group, by name
    let mut counted = db::table("dynamic_groups").filter(col("type").eq(kind.r#type()));
    if !user.is_admin {
        counted = counted.filter(col("user_id").eq(user.id));
    }
    let counts: Vec<PlaylistCount> = counted
        .group_by(["playlist_id"])
        .select(["playlist_id"])
        .add_select([col("id").count().alias("total")])
        .get()
        .await?;
    let counts: HashMap<i64, i64> = counts.into_iter().map(|row| (row.playlist_id, row.total)).collect();
    let playlists = Playlist::query()
        .filter(Playlist::id.is_in(counts.keys().copied().collect::<Vec<_>>()))
        .order_by(Playlist::name.asc())
        .get()
        .await?;
    let mut tabs = vec![TableTab::new(
        "all",
        &lang::get!("All Sources"),
        None,
        Some(counts.values().sum()),
    )];
    for playlist in &playlists {
        tabs.push(TableTab::new(
            &playlist.id.to_string(),
            &playlist.name,
            None,
            counts.get(&playlist.id).copied(),
        ));
    }
    let active_tab = query
        .active_tab
        .clone()
        .filter(|tab| tabs.iter().any(|offered| &offered.name == tab))
        .unwrap_or_else(|| "all".to_owned());

    let mut builder = visible(&user, Some(kind));
    if let Ok(playlist_id) = active_tab.parse::<i64>() {
        builder = builder.filter(DynamicGroup::playlist_id.eq(playlist_id));
    }
    let table_query = resource::TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone().or_else(|| Some("name".to_owned())),
        direction: query.direction,
        page: query.page,
    };
    let (groups, sort, pagination) =
        resource::paginate(builder, &table_query, &["name"], &["name", "last_synced_at"], "id").await?;

    // `withCount('channels'|'series')` and the playlists' rules, for the rows shown
    let ids: Vec<i64> = groups.iter().map(|group| group.id).collect();
    let members: Vec<(i64, i64)> = db::table("dynamic_group_items")
        .filter(col("dynamic_group_id").is_in(ids))
        .filter(col("item_type").eq(kind.item_type()))
        .group_by(["dynamic_group_id"])
        .select(["dynamic_group_id"])
        .add_select([col("id").count().alias("total")])
        .get()
        .await?;
    let members: HashMap<i64, i64> = members.into_iter().collect();
    let mut configs: HashMap<i64, (String, Vec<Map<String, Value>>)> = HashMap::new();
    for playlist in Playlist::query()
        .filter(Playlist::id.is_in(groups.iter().map(|group| group.playlist_id).collect::<Vec<_>>()))
        .get()
        .await?
    {
        let rules = rules::stored_rules(&playlist);
        configs.insert(playlist.id, (playlist.name, rules));
    }
    let now = laravel::time::Timestamp::now();
    let rows = groups
        .into_iter()
        .map(|group| {
            let (playlist_name, config) = configs
                .get(&group.playlist_id)
                .map(|(name, rules)| (name.clone(), rules.as_slice()))
                .unwrap_or_default();
            let index = rule_index(&group, config);
            // The rule's "Cache group members", off while caching is off in Settings
            let caches =
                caching && index.is_some_and(|index| config[index].get("cache_enabled").is_some_and(php_json::truthy));
            let mut actions = vec!["delete"];
            if index.is_some() {
                actions.push("edit");
            }
            actions.push("view");
            Row::new(group.id.to_string())
                .cell("playlist", playlist_name)
                .cell("source", source_label(&group.kind, &group.source))
                .cell("name", group.name.clone())
                .cell("enabled", group.enabled)
                .cell("cache_enabled", caches)
                .cell("items", members.get(&group.id).copied().unwrap_or(0))
                .cell(
                    "last_synced_at",
                    json!(group.last_synced_at.map(|at| since(at, now, &timezone))),
                )
                .actions(&actions)
        })
        .collect();

    let mut cache_column = Column::boolean("cache_enabled", "Caching Enabled");
    if !caching {
        cache_column = cache_column.tooltip(&lang::get!("Caching is currently disabled in Settings."));
    }
    let mut header_actions = Vec::new();
    if available().await? {
        let (label, path) = match kind {
            Kind::Vod => ("Create VOD Dynamic Group", Kind::Vod.path()),
            Kind::Series => ("Create Series Dynamic Group", Kind::Series.path()),
        };
        let create = match active_tab.parse::<i64>() {
            Ok(playlist_id) => format!("{path}/create?playlist={playlist_id}"),
            Err(_) => format!("{path}/create"),
        };
        header_actions.push(
            Action::visit("create", label, create)
                .icon(Icon::Plus)
                .variant(Variant::Default),
        );
    }
    let table = Table {
        tabs,
        active_tab: Some(active_tab),
        columns: vec![
            Column::text("playlist", "Playlist"),
            Column::badge("source", "Source"),
            Column::text("name", "Name").sortable(),
            Column::boolean("enabled", "Enabled"),
            cache_column,
            Column::text("items", "Items"),
            Column::text("last_synced_at", "Last Synced").sortable(),
        ],
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions,
        row_actions: vec![
            Action::delete("delete", "Delete", "/dynamic-groups/{key}")
                .icon_only()
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
            Action::visit("edit", "Edit", "/dynamic-groups/{key}/edit")
                .icon(Icon::Pencil)
                .icon_only(),
            Action::visit("view", "View", "/dynamic-groups/{key}")
                .icon(Icon::Eye)
                .icon_only(),
        ],
        bulk_actions: Vec::new(),
        record_action: Some("view".to_owned()),
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: lang::get!("No Dynamic Groups configured"),
    };
    let subheading = match kind {
        Kind::Vod => {
            "Virtual categories built from TMDB lists, like Trending, Popular, In Theatres or a streaming service's catalog. Each group matches a playlist's movies by TMDB ID, refreshes daily and on playlist sync, and appears in that playlist's Xtream VOD categories."
        }
        Kind::Series => {
            "Virtual categories built from TMDB lists, like Trending, Popular, a TV network or a streaming service's catalog. Each group matches a playlist's series by TMDB ID, refreshes daily and on playlist sync, and appears in that playlist's Xtream series categories."
        }
    };
    Ok(Index {
        title: lang::get!("Dynamic Groups"),
        subheading: lang::get!(subheading),
        table,
    }
    .render())
}

/// The listing a group belongs to, on its playlist's tab (`rootIndexUrl()`).
pub(super) fn index_url(group: &DynamicGroup) -> String {
    format!("{}?activeTab={}", Kind::of(&group.kind).path(), group.playlist_id)
}

/// Where a delete came from: `view` for the group's own page.
#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct DestroyQuery {
    from: Option<String>,
}

/// Delete the group, and its rule from the playlist's config (the model's `deleted` hook), so
/// the next sync doesn't make it again. From its own page, back to its listing.
pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<DestroyQuery>,
) -> laravel::Result<Redirect> {
    let group = find(&user, id).await?;
    let (kind, source, name) = owned_identity(&group);
    let from_view = query.from.as_deref() == Some("view");
    let target = index_url(&group);
    let playlist_id = group.playlist_id;
    // `delete()` in a transaction, so the row and its rule go together
    db::transaction(async |_| {
        group.delete().await?;
        crate::media::dynamic_groups::remove_rule(playlist_id, (&kind, &source, &name)).await
    })
    .await?;
    toast("success", "Deleted", None)?;
    Ok(if from_view {
        Redirect::to(target)
    } else {
        Redirect::back()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // The labels are translated, which needs the application
    #[tokio::test]
    async fn labels_sources_by_their_content_type() {
        let app = crate::app::configure()
            .replace_env(laravel::config::Env::default())
            .create();
        app.scope(async || {
            assert_eq!(source_label("vod", "now_playing"), "In Theatres");
            assert_eq!(source_label("series", "tmdb_network"), "By TV Network");
            assert_eq!(source_label("series", "unknown"), "unknown");
        })
        .await;
    }
}
