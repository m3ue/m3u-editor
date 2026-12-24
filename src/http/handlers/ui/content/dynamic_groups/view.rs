//! A Dynamic Group's page (`ViewDynamicGroup` and `DynamicGroupResource::infolist()`): its
//! details, what its last pipeline sync added and removed, and its members in their TMDB order.

use std::collections::{HashMap, HashSet};

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel_rust_wayfinder::Page;
use laravel_rust_wayfinder::typescript;
use serde::Serialize;
use serde_json::Value;
#[cfg(test)]
use serde_json::json;

use super::{Kind, config, find, index_url, rule_index, source_label};
use crate::http::handlers::ui::resource::list::since;
use crate::http::handlers::ui::resource::{
    Action, Column, Icon, Listing, Row, SortKey, Table, TableQuery, Tone, Variant,
};
use crate::media::tmdb::client::TV_NETWORKS;
use crate::models::{Category, Channel, DynamicGroup, Playlist, Series, SyncRun, User};
use crate::support::json as php_json;
use crate::support::settings::GeneralSettings;
use laravel::lang;

/// How many of the added and removed items are listed.
const SHOWN: usize = 50;

/// The group's page.
#[derive(Page)]
#[page("dynamic-groups/Show")]
pub struct Show {
    group: GroupSummary,
    actions: Vec<Action>,
    added: Vec<DiffItem>,
    removed: Vec<DiffItem>,
    members_label: String,
    table: Table,
}

/// The infolist's details.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct GroupSummary {
    id: i64,
    name: String,
    kind: String,
    playlist: Option<String>,
    source: String,
    last_synced: Option<String>,
    /// "Since previous sync": `baseline`, or `+n` and `-n`.
    diff: Vec<DiffBadge>,
    tmdb_params: Vec<(String, String)>,
}

#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct DiffBadge {
    label: String,
    tone: Tone,
}

/// An item the last sync added or removed, linked to its page while it's still there.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct DiffItem {
    title: String,
    url: Option<String>,
}

/// `formatTmdbParams()`: each param as text (a list joined, a network named), `-` when empty.
fn tmdb_params(params: Option<&Value>) -> Vec<(String, String)> {
    let Some(Value::Object(params)) = params else {
        return Vec::new();
    };
    params
        .iter()
        .map(|(key, value)| {
            let mut resolved = match value {
                Value::Array(items) => items.iter().map(php_json::to_string).collect::<Vec<_>>().join(", "),
                other => php_json::to_string(other),
            };
            if key == "network_id"
                && let Some(id) = php_json::to_string(value).parse::<i64>().ok()
                && let Some((_, network)) = TV_NETWORKS.iter().find(|(known, _)| *known == id)
            {
                resolved = format!("{network} ({id})");
            }
            // `! empty($resolved)`: "0" reads as empty too
            let shown = if resolved.is_empty() || resolved == "0" {
                "-".to_owned()
            } else {
                resolved
            };
            (key.clone(), shown)
        })
        .collect()
}

/// A run's members, the marker row (item 0) left out.
async fn snapshot(group_id: i64, run_id: i64) -> laravel::Result<Vec<i64>> {
    db::table("dynamic_group_item_snapshots")
        .filter(col("dynamic_group_id").eq(group_id))
        .filter(col("sync_run_id").eq(run_id))
        .filter(col("item_id").ne(0))
        .pluck("item_id")
        .await
}

/// `diff()` of two id lists, in the first's order.
fn minus(ids: &[i64], other: &[i64]) -> Vec<i64> {
    let other: HashSet<i64> = other.iter().copied().collect();
    ids.iter().copied().filter(|id| !other.contains(id)).collect()
}

/// `computeSyncDiff()`: the last run the user can see, whether it had one before it, and what
/// changed between them.
struct SyncDiff {
    last_run: Option<SyncRun>,
    has_previous: bool,
    added: Vec<i64>,
    removed: Vec<i64>,
}

async fn sync_diff(user: &User, group: &DynamicGroup) -> laravel::Result<SyncDiff> {
    let none = SyncDiff {
        last_run: None,
        has_previous: false,
        added: Vec::new(),
        removed: Vec::new(),
    };
    let latest: Option<i64> = db::table("dynamic_group_item_snapshots")
        .filter(col("dynamic_group_id").eq(group.id))
        .filter(col("sync_run_id").is_not_null())
        .max("sync_run_id")
        .await?;
    let Some(latest) = latest else {
        return Ok(none);
    };
    // `visibleTo()`: an admin's every run, else the user's own
    let mut runs = SyncRun::query().filter(SyncRun::id.eq(latest));
    if !user.is_admin {
        runs = runs.filter(SyncRun::user_id.eq(user.id));
    }
    let Some(run) = runs.first().await? else {
        return Ok(none);
    };
    let current = snapshot(group.id, latest).await?;
    let previous: Option<i64> = db::table("dynamic_group_item_snapshots")
        .filter(col("dynamic_group_id").eq(group.id))
        .filter(col("sync_run_id").lt(latest))
        .filter(col("sync_run_id").is_not_null())
        .max("sync_run_id")
        .await?;
    let Some(previous) = previous else {
        return Ok(SyncDiff {
            last_run: Some(run),
            has_previous: false,
            added: current,
            removed: Vec::new(),
        });
    };
    let previous = snapshot(group.id, previous).await?;
    Ok(SyncDiff {
        last_run: Some(run),
        has_previous: true,
        added: minus(&current, &previous),
        removed: minus(&previous, &current),
    })
}

/// The first 50 ids as their titles (`#id` once the item is gone), linked to their pages, then
/// how many more there are.
async fn items(group: &DynamicGroup, ids: &[i64]) -> laravel::Result<Vec<DiffItem>> {
    let shown: Vec<i64> = ids.iter().copied().take(SHOWN).collect();
    // The item's type from any of its snapshots: a removed one is only in an earlier run's
    let types: HashMap<i64, String> = db::table("dynamic_group_item_snapshots")
        .select(["item_id", "item_type"])
        .filter(col("dynamic_group_id").eq(group.id))
        .filter(col("item_id").is_in(shown.clone()))
        .get::<(i64, String)>()
        .await?
        .into_iter()
        .collect();
    let of_type = |kind: Kind| -> Vec<i64> {
        shown
            .iter()
            .copied()
            .filter(|id| types.get(id).map(String::as_str) == Some(kind.item_type()))
            .collect()
    };
    let channels: HashMap<i64, Option<String>> = db::table("channels")
        .select(["id", "title"])
        .filter(col("id").is_in(of_type(Kind::Vod)))
        .get::<(i64, Option<String>)>()
        .await?
        .into_iter()
        .collect();
    let series: HashMap<i64, Option<String>> = db::table("series")
        .select(["id", "name"])
        .filter(col("id").is_in(of_type(Kind::Series)))
        .get::<(i64, Option<String>)>()
        .await?
        .into_iter()
        .collect();
    let mut items: Vec<DiffItem> = shown
        .iter()
        .map(|id| {
            let kind = types.get(id).map(String::as_str);
            let (title, url) = if kind == Some(Kind::Vod.item_type()) && channels.contains_key(id) {
                (channels[id].clone(), Some(format!("/vods/{id}/edit")))
            } else if kind == Some(Kind::Series.item_type()) && series.contains_key(id) {
                (series[id].clone(), Some(format!("/series/{id}/edit")))
            } else {
                (None, None)
            };
            DiffItem {
                title: title
                    .filter(|title| !title.is_empty())
                    .unwrap_or_else(|| format!("#{id}")),
                url,
            }
        })
        .collect();
    if ids.len() > SHOWN {
        items.push(DiffItem {
            title: lang::get!("and :count more…", count = (ids.len() - SHOWN).to_string()),
            url: None,
        });
    }
    Ok(items)
}

/// A member of the group, as its table shows it.
struct Member {
    id: i64,
    position: i64,
    title: String,
    group: String,
    year: String,
    tmdb_id: String,
    enabled: bool,
}

/// The group's members (`ChannelsRelationManager` or `SeriesRelationManager`), in their TMDB
/// order (`dynamic_group_items.position`). A group holds one TMDB list's matches, so a few
/// hundred at most, paged in memory.
async fn members(group: &DynamicGroup, kind: Kind) -> laravel::Result<Vec<Member>> {
    let positions: HashMap<i64, i64> = db::table("dynamic_group_items")
        .select(["item_id", "position"])
        .filter(col("dynamic_group_id").eq(group.id))
        .filter(col("item_type").eq(kind.item_type()))
        .get::<(i64, i32)>()
        .await?
        .into_iter()
        .map(|(id, position)| (id, i64::from(position)))
        .collect();
    let ids: Vec<i64> = positions.keys().copied().collect();
    let text = |value: Option<String>| value.unwrap_or_default();
    let members = match kind {
        Kind::Vod => Channel::query()
            .filter(Channel::id.is_in(ids))
            .get()
            .await?
            .into_iter()
            .map(|channel| Member {
                id: channel.id,
                position: positions.get(&channel.id).copied().unwrap_or_default(),
                title: text(
                    channel
                        .title_custom
                        .clone()
                        .filter(|title| !title.is_empty())
                        .or(channel.title),
                ),
                group: text(channel.group),
                year: text(channel.year),
                tmdb_id: text(channel.tmdb_id),
                enabled: channel.enabled.unwrap_or(false),
            })
            .collect(),
        Kind::Series => {
            let series = Series::query().filter(Series::id.is_in(ids)).get().await?;
            let categories: HashMap<i64, String> = Category::query()
                .filter(
                    Category::id.is_in(
                        series
                            .iter()
                            .filter_map(|series| series.category_id)
                            .collect::<Vec<_>>(),
                    ),
                )
                .get()
                .await?
                .into_iter()
                .map(|category| (category.id, category.name.unwrap_or_default()))
                .collect();
            series
                .into_iter()
                .map(|series| Member {
                    id: series.id,
                    position: positions.get(&series.id).copied().unwrap_or_default(),
                    title: text(series.name),
                    group: series
                        .category_id
                        .and_then(|id| categories.get(&id).cloned())
                        .unwrap_or_default(),
                    year: series
                        .release_date
                        .map(|date| date.chars().take(4).collect())
                        .unwrap_or_default(),
                    tmdb_id: text(series.tmdb_id),
                    enabled: series.enabled.unwrap_or(false),
                })
                .collect()
        }
    };
    Ok(members)
}

/// The members' table.
async fn table(group: &DynamicGroup, kind: Kind, query: &TableQuery) -> laravel::Result<Table> {
    let mut members = members(group, kind).await?;
    members.sort_by_key(|member| (member.position, member.id));
    let listing = Listing {
        items: members,
        searchable: |member: &Member| member.title.clone(),
        sort_key: |member: &Member, column: &str| match column {
            "title" => Some(SortKey::Text(member.title.to_lowercase())),
            "position" => Some(SortKey::Number(member.position as f64)),
            _ => None,
        },
    };
    let (members, sort, pagination) = listing.query(query, &["title", "position"]);
    let edit = match kind {
        Kind::Vod => "/vods",
        Kind::Series => "/series",
    };
    let rows = members
        .into_iter()
        .map(|member| {
            Row::new(member.id.to_string())
                .cell("position", member.position + 1)
                .cell("title", member.title)
                .cell("group", member.group)
                .cell("year", member.year)
                .cell("tmdb_id", member.tmdb_id)
                .cell("enabled", member.enabled)
                .actions(&["edit"])
        })
        .collect();
    let group_label = match kind {
        Kind::Vod => "Group",
        Kind::Series => "Category",
    };
    Ok(Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("position", "#").sortable(),
            Column::text("title", "Title").sortable(),
            Column::text("group", group_label),
            Column::text("year", "Year"),
            Column::text("tmdb_id", "TMDB ID"),
            Column::boolean("enabled", "Enabled"),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![
            Action::visit("edit", "Edit", format!("{edit}/{{key}}/edit"))
                .icon(Icon::Pencil)
                .icon_only(),
        ],
        bulk_actions: Vec::new(),
        record_action: Some("edit".to_owned()),
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: lang::get!("No items"),
    })
}

/// The group's page.
pub async fn show(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let group = find(&user, id).await?;
    let kind = Kind::of(&group.kind);
    let playlist = Playlist::query().find(group.playlist_id).await?;
    let timezone = GeneralSettings::load().await?.timezone();
    let diff = sync_diff(&user, &group).await?;

    // The last run's start, else the group's own last sync
    let last_synced = diff
        .last_run
        .as_ref()
        .and_then(|run| run.started_at)
        .or(group.last_synced_at)
        .map(|at| since(at, laravel::time::Timestamp::now(), &timezone));
    let badges = if diff.last_run.is_none() {
        Vec::new()
    } else if !diff.has_previous {
        vec![DiffBadge {
            label: lang::get!("baseline"),
            tone: Tone::Gray,
        }]
    } else {
        let mut badges = Vec::new();
        if !diff.added.is_empty() {
            badges.push(DiffBadge {
                label: format!("+{}", diff.added.len()),
                tone: Tone::Success,
            });
        }
        if !diff.removed.is_empty() {
            badges.push(DiffBadge {
                label: format!("-{}", diff.removed.len()),
                tone: Tone::Danger,
            });
        }
        badges
    };

    let mut actions = vec![
        Action::visit("back", "Back to Dynamic Groups", index_url(&group))
            .icon(Icon::ArrowLeft)
            .variant(Variant::Outline),
    ];
    if rule_index(&group, &config(group.playlist_id).await?).is_some() {
        actions.push(Action::visit("edit", "Edit", format!("/dynamic-groups/{}/edit", group.id)).icon(Icon::Pencil));
    }
    actions.push(
        Action::delete("delete", "Delete", format!("/dynamic-groups/{}?from=view", group.id))
            .variant(Variant::Destructive)
            .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
    );

    let summary = GroupSummary {
        id: group.id,
        name: group.name.clone(),
        kind: lang::get!(match kind {
            Kind::Vod => "VOD",
            Kind::Series => "Series",
        }),
        playlist: playlist.map(|playlist| playlist.name),
        source: source_label(&group.kind, &group.source),
        last_synced,
        diff: badges,
        tmdb_params: tmdb_params(group.tmdb_params.as_ref()),
    };
    Ok(Show {
        added: items(&group, &diff.added).await?,
        removed: items(&group, &diff.removed).await?,
        members_label: lang::get!(match kind {
            Kind::Vod => "Movies",
            Kind::Series => "Series",
        }),
        table: table(&group, kind, &query).await?,
        group: summary,
        actions,
    }
    .render())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_tmdb_params_as_the_infolist_does() {
        assert_eq!(
            tmdb_params(Some(
                &json!({"network_id": 213, "pages": 3, "region": null, "ids": [1, 2]})
            )),
            vec![
                ("network_id".to_owned(), "Netflix (213)".to_owned()),
                ("pages".to_owned(), "3".to_owned()),
                ("region".to_owned(), "-".to_owned()),
                ("ids".to_owned(), "1, 2".to_owned()),
            ]
        );
        assert!(tmdb_params(Some(&json!([]))).is_empty());
    }

    #[test]
    fn diffs_keep_the_first_lists_order() {
        assert_eq!(minus(&[3, 1, 2], &[1]), vec![3, 2]);
    }
}
