//! An alias's Channel Filter tab: the bouquets it's assigned, and the live groups, VOD groups and
//! series categories it allows, picked from its target's groups (a standard playlist's provider
//! groups and its own custom ones, each source of a merged playlist's, or a custom playlist's
//! groups and tags), with the order its live groups go out in.
//!
//! A standard or custom alias stores names; a merged one `{playlist_id, name}` pairs, which the
//! pickers carry as `playlist_id:name` tokens (`PlaylistAlias::selectionToken()`).

use std::collections::{BTreeMap, HashMap};

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::{Map, Value, json};

use super::super::sources::processing::{category_names, group_names, label_for};
use super::AliasRow;
use crate::http::handlers::ui::resource::{
    Choice, CreateOption, CreatedOption, Field, FormSection, FormTab, Icon, Picked, TableSelectColumn, TableSelectPage,
    TableSelectQuery, TableSelectRow, Tone,
};
use crate::models::User;
use crate::playlist::output::channels::{CHANNEL_MORPH, SERIES_MORPH};
use crate::support::lang;

/// What an alias points at, for its filter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Source {
    Standard(i64),
    Custom { id: i64, uuid: String },
    Merged(i64),
}

impl Source {
    /// The alias's target, when it's the user's.
    pub(super) async fn of(alias: &AliasRow, user_id: i64) -> laravel::Result<Option<Self>> {
        Self::of_target(
            user_id,
            alias.playlist_id,
            alias.custom_playlist_id,
            alias.merged_playlist_id,
        )
        .await
    }

    /// The playlist, custom playlist or merged playlist the columns name, when it's the user's.
    pub(super) async fn of_target(
        user_id: i64,
        playlist_id: Option<i64>,
        custom_playlist_id: Option<i64>,
        merged_playlist_id: Option<i64>,
    ) -> laravel::Result<Option<Self>> {
        let owned = |table: &'static str, id: i64| {
            db::table(table)
                .filter(col("id").eq(id) & col("user_id").eq(user_id))
                .exists()
        };
        if let Some(id) = playlist_id {
            return Ok(owned("playlists", id).await?.then_some(Self::Standard(id)));
        }
        if let Some(id) = custom_playlist_id {
            let uuid: Option<String> = db::table("custom_playlists")
                .filter(col("id").eq(id) & col("user_id").eq(user_id))
                .value("uuid")
                .await?;
            return Ok(uuid.map(|uuid| Self::Custom { id, uuid }));
        }
        if let Some(id) = merged_playlist_id {
            return Ok(owned("merged_playlists", id).await?.then_some(Self::Merged(id)));
        }
        Ok(None)
    }

    /// The bouquets' target column (`scopeBouquetsToTarget()`).
    pub(super) fn bouquet_target(&self) -> (&'static str, i64) {
        match self {
            Self::Standard(id) => ("playlist_id", *id),
            Self::Custom { id, .. } => ("custom_playlist_id", *id),
            Self::Merged(id) => ("merged_playlist_id", *id),
        }
    }

    /// The playlists whose groups label and order the live groups
    /// (`sourcePlaylistIdsForRecord($record, 'live')`): none for a custom playlist.
    async fn live_playlist_ids(&self) -> laravel::Result<Vec<i64>> {
        match self {
            Self::Standard(id) => Ok(vec![*id]),
            Self::Merged(id) => merged_sources(*id, Kind::Live).await,
            Self::Custom { .. } => Ok(Vec::new()),
        }
    }
}

/// The three pickers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Live,
    Vod,
    Categories,
}

impl Kind {
    pub(super) const ALL: [Self; 3] = [Self::Live, Self::Vod, Self::Categories];

    pub(super) fn parse(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.slug() == slug)
    }

    pub(super) fn slug(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Vod => "vod",
            Self::Categories => "categories",
        }
    }

    /// The `group_filter` key (`CONTENT_FILTER_KEYS`).
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Live => "selected_groups",
            Self::Vod => "selected_vod_groups",
            Self::Categories => "selected_categories",
        }
    }

    /// The custom picker's field (`SourceGroupModalSelect::customPicksPath()`).
    pub(super) fn custom_picks(self) -> String {
        format!("custom_group_picks_{}", self.key())
    }

    /// The merged pivot's switch (`include_live`, `include_vod`, `include_series`).
    fn include_column(self) -> &'static str {
        match self {
            Self::Live => "include_live",
            Self::Vod => "include_vod",
            Self::Categories => "include_series",
        }
    }
}

/// A merged playlist's source playlists contributing `kind` (`sourcePlaylistIds($type)`).
async fn merged_sources(id: i64, kind: Kind) -> laravel::Result<Vec<i64>> {
    db::table("merged_playlist_playlist")
        .filter(col("merged_playlist_id").eq(id) & col(kind.include_column()).eq(true))
        .order_by(col("playlist_id").asc())
        .pluck("playlist_id")
        .await
}

/// A picker's row.
pub(super) struct Candidate {
    pub value: String,
    pub label: String,
}

/// A standard playlist's provider groups (categories) of `kind`, by name.
async fn provider_names(playlist_id: i64, kind: Kind) -> laravel::Result<Vec<String>> {
    let names: Vec<String> = match kind {
        Kind::Categories => {
            db::table("source_categories")
                .filter(col("playlist_id").eq(playlist_id))
                .order_by(col("name").asc())
                .pluck("name")
                .await?
        }
        _ => {
            db::table("source_groups")
                .filter(col("playlist_id").eq(playlist_id) & col("type").eq(kind.slug()))
                .order_by(col("name").asc())
                .pluck("name")
                .await?
        }
    };
    let mut names = names;
    names.dedup();
    Ok(names)
}

/// The renamed groups (categories) of a playlist, by provider name.
async fn custom_labels(playlist_id: i64, kind: Kind) -> laravel::Result<BTreeMap<String, String>> {
    match kind {
        Kind::Categories => category_names(playlist_id).await,
        _ => group_names(playlist_id, kind.slug()).await,
    }
}

/// `SourceGroupModalSelect::customGroupOptions()`: the playlist's own groups (categories the
/// provider didn't supply), by internal name, marked "(custom)".
pub(super) async fn custom_group_options(playlist_id: i64, kind: Kind) -> laravel::Result<Vec<Choice>> {
    #[derive(db::FromRow)]
    struct Named {
        name: Option<String>,
        name_internal: Option<String>,
    }
    let rows: Vec<Named> = match kind {
        Kind::Categories => {
            db::table("categories")
                .select(["name", "name_internal"])
                .filter(
                    col("playlist_id").eq(playlist_id)
                        & col("name_internal").is_not_null()
                        & !db::exists(db::table("source_categories").filter(
                            col("source_categories.playlist_id").eq(col("categories.playlist_id"))
                                & col("source_categories.name").eq(col("categories.name_internal")),
                        )),
                )
                .order_by(col("name").asc())
                .get()
                .await?
        }
        _ => {
            db::table("groups")
                .select(["name", "name_internal"])
                .filter(
                    col("playlist_id").eq(playlist_id)
                        & col("type").eq(kind.slug())
                        & col("custom").eq(true)
                        & col("deleted_at").is_null()
                        & col("name_internal").is_not_null()
                        & !db::exists(db::table("source_groups").filter(
                            col("source_groups.playlist_id").eq(col("groups.playlist_id"))
                                & col("source_groups.type").eq(col("groups.type"))
                                & col("source_groups.name").eq(col("groups.name_internal")),
                        )),
                )
                .order_by(col("name").asc())
                .get()
                .await?
        }
    };
    let custom = lang::trans("(custom)", &[]);
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let internal = row.name_internal?;
            let name = row.name.unwrap_or_default();
            Some(Choice::new(&internal, &format!("{name} {custom}")))
        })
        .collect())
}

/// A custom playlist's selectable names (`filterableGroupsQuery()`,
/// `filterableCategoriesQuery()`): its tags on its enabled members of `kind`, and the provider
/// group (category) of those carrying none of its tags.
async fn custom_playlist_names(id: i64, uuid: &str, kind: Kind) -> laravel::Result<Vec<String>> {
    let (tag_type, morph, members, id_column) = if kind == Kind::Categories {
        (
            format!("{uuid}-category"),
            SERIES_MORPH,
            db::table("series_custom_playlist")
                .join("series", col("series.id").eq(col("series_custom_playlist.series_id")))
                .filter(col("series_custom_playlist.custom_playlist_id").eq(id) & col("series.enabled").eq(true))
                .select(["series.id"]),
            "series.id",
        )
    } else {
        (
            uuid.to_owned(),
            CHANNEL_MORPH,
            db::table("channel_custom_playlist")
                .join(
                    "channels",
                    col("channels.id").eq(col("channel_custom_playlist.channel_id")),
                )
                .filter(
                    col("channel_custom_playlist.custom_playlist_id").eq(id)
                        & col("channels.enabled").eq(true)
                        & col("channels.is_vod").eq(kind == Kind::Vod),
                )
                .select(["channels.id"]),
            "channels.id",
        )
    };
    let tags: Vec<Value> = db::table("tags")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .filter(
            col("tags.type").eq(tag_type.as_str())
                & col("taggables.taggable_type").eq(morph)
                & col("taggables.taggable_id").is_in(members.clone()),
        )
        .pluck("tags.name")
        .await?;
    // `tags.name->en`: only a string translation is a name
    let mut names: Vec<String> = tags
        .iter()
        .filter_map(|name| name.get("en").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let untagged = !db::exists(
        db::table("taggables")
            .join("tags", col("tags.id").eq(col("taggables.tag_id")))
            .filter(
                col("taggables.taggable_id").eq(col(id_column))
                    & col("taggables.taggable_type").eq(morph)
                    & col("tags.type").eq(tag_type.as_str()),
            ),
    );
    let fallback: Vec<Option<String>> = if kind == Kind::Categories {
        db::table("categories")
            .join("series", col("series.category_id").eq(col("categories.id")))
            .filter(col("series.id").is_in(members) & untagged)
            .pluck("categories.name")
            .await?
    } else {
        db::table("channels")
            .filter(col("channels.id").is_in(members) & col("channels.group").is_not_null() & untagged)
            .pluck("channels.group")
            .await?
    };
    names.extend(fallback.into_iter().flatten());
    names.retain(|name| !name.is_empty());
    names.sort();
    names.dedup();
    Ok(names)
}

/// Every row a picker offers.
pub(super) async fn candidates(source: &Source, kind: Kind) -> laravel::Result<Vec<Candidate>> {
    match source {
        Source::Standard(id) => {
            let custom = custom_labels(*id, kind).await?;
            Ok(provider_names(*id, kind)
                .await?
                .into_iter()
                .map(|name| Candidate {
                    label: label_for(&name, &custom),
                    value: name,
                })
                .collect())
        }
        Source::Merged(id) => {
            let mut rows = Vec::new();
            for playlist_id in merged_sources(*id, kind).await? {
                let playlist: String = db::table("playlists")
                    .filter(col("id").eq(playlist_id))
                    .value("name")
                    .await?
                    .unwrap_or_default();
                let custom = custom_labels(playlist_id, kind).await?;
                for name in provider_names(playlist_id, kind).await? {
                    // `labelsById()`: the source playlist's name appended
                    let label = format!("{} ({playlist})", label_for(&name, &custom));
                    rows.push(Candidate {
                        value: format!("{playlist_id}:{name}"),
                        label,
                    });
                }
            }
            Ok(rows)
        }
        Source::Custom { id, uuid } => Ok(custom_playlist_names(*id, uuid, kind)
            .await?
            .into_iter()
            .map(|name| Candidate {
                label: name.clone(),
                value: name,
            })
            .collect()),
    }
}

/// A picker's table (`SourceGroupsTable`, `SourceCategoriesTable`,
/// `CustomPlaylistGroupsTable`, `CustomPlaylistCategoriesTable`): searched, sorted by name,
/// filtered by what's picked, and paged.
pub async fn picker_rows(
    Authenticated(user): Authenticated<User>,
    Params((id, kind)): Params<(i64, String)>,
    Valid(query): Valid<TableSelectQuery>,
) -> laravel::Result<Json<TableSelectPage>> {
    let alias = super::find(&user, id).await?;
    let kind = Kind::parse(&kind).or_abort(404)?;
    let source = Source::of(&alias, user.id).await?.or_abort(404)?;
    Ok(Json(picker_page(candidates(&source, kind).await?, &query)))
}

/// A picker's page of `rows`: searched, sorted by name, filtered by what's picked, and paged.
pub(super) fn picker_page(mut rows: Vec<Candidate>, query: &TableSelectQuery) -> TableSelectPage {
    if let Some(search) = query.search() {
        let search = search.to_lowercase();
        rows.retain(|row| row.label.to_lowercase().contains(&search) || row.value.to_lowercase().contains(&search));
    }
    match query.picked() {
        Picked::Only => rows.retain(|row| query.picked.contains(&row.value)),
        Picked::Not => rows.retain(|row| !query.picked.contains(&row.value)),
        Picked::All => {}
    }
    rows.sort_by_key(|row| row.label.to_lowercase());
    if query.sort_by(&["name"]).is_some() && query.descending {
        rows.reverse();
    }
    let total = rows.len() as u64;
    let per_page = query.per_page() as usize;
    let skip = (query.page.max(1) as usize - 1) * per_page;
    TableSelectPage {
        rows: rows
            .into_iter()
            .skip(skip)
            .take(per_page)
            .map(|row| TableSelectRow {
                cells: BTreeMap::from([("name".to_owned(), row.label.clone())]),
                value: row.value,
                label: row.label,
            })
            .collect(),
        total,
    }
}

/// A selection's names (`selectionNames()`): bare names, or the pairs' names.
pub(super) fn selection_names(selection: Option<&Value>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for item in selection.and_then(Value::as_array).into_iter().flatten() {
        let name = match item {
            Value::Object(pair) => pair.get("name").and_then(Value::as_str),
            other => other.as_str(),
        };
        if let Some(name) = name.filter(|name| !name.is_empty())
            && !names.iter().any(|known| known == name)
        {
            names.push(name.to_owned());
        }
    }
    names
}

/// A merged selection's pairs as tokens (`selectionPairs()`, `selectionToken()`).
pub(super) fn selection_tokens(selection: Option<&Value>) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    for item in selection.and_then(Value::as_array).into_iter().flatten() {
        let Value::Object(pair) = item else { continue };
        let playlist_id = pair.get("playlist_id").and_then(|id| match id {
            Value::Number(number) => number.as_i64(),
            Value::String(text) => text.parse().ok(),
            _ => None,
        });
        let name = pair.get("name").and_then(Value::as_str).filter(|name| !name.is_empty());
        if let (Some(playlist_id), Some(name)) = (playlist_id, name) {
            let token = format!("{playlist_id}:{name}");
            if !tokens.contains(&token) {
                tokens.push(token);
            }
        }
    }
    tokens
}

/// A token's pair.
pub(super) fn token_pair(token: &str) -> Option<Value> {
    let (playlist_id, name) = token.split_once(':')?;
    let playlist_id: i64 = playlist_id.parse().ok()?;
    (!name.is_empty()).then(|| json!({"playlist_id": playlist_id, "name": name}))
}

/// An assigned bouquet.
#[derive(db::FromRow, Clone)]
struct AssignedBouquet {
    id: i64,
    name: String,
    kind: Option<String>,
    group_selections: Option<Value>,
}

impl AssignedBouquet {
    fn is_block(&self) -> bool {
        self.kind.as_deref() == Some("block")
    }

    fn names(&self, kind: Kind) -> Vec<String> {
        selection_names(
            self.group_selections
                .as_ref()
                .and_then(|selections| selections.get(kind.key())),
        )
    }
}

/// The user's bouquets for the target, by name (the select's options).
async fn bouquet_choices(user: &User, source: &Source) -> laravel::Result<Vec<Choice>> {
    let (column, id) = source.bouquet_target();
    let bouquets: Vec<AssignedBouquet> = db::table("bouquets")
        .select(["id", "name", "kind", "group_selections"])
        .filter(col("user_id").eq(user.id) & col(column).eq(id))
        .order_by(col("name").asc())
        .get()
        .await?;
    Ok(bouquets
        .iter()
        .map(|bouquet| Choice::new(&bouquet.id.to_string(), &bouquet.name))
        .collect())
}

/// The alias's bouquets for its target, in the order they were assigned (pivot id order).
async fn assigned(alias_id: i64, user_id: i64, source: &Source) -> laravel::Result<Vec<AssignedBouquet>> {
    let (column, id) = source.bouquet_target();
    db::table("bouquet_playlist_alias")
        .join(
            "bouquets",
            col("bouquets.id").eq(col("bouquet_playlist_alias.bouquet_id")),
        )
        .select([
            "bouquets.id",
            "bouquets.name",
            "bouquets.kind",
            "bouquets.group_selections",
        ])
        .filter(
            col("bouquet_playlist_alias.playlist_alias_id").eq(alias_id)
                & col("bouquets.user_id").eq(user_id)
                & col(format!("bouquets.{column}")).eq(id),
        )
        .order_by(col("bouquet_playlist_alias.id").asc())
        .get()
        .await
}

/// `bouquetContributionSummary()`.
fn contribution_summary(bouquets: &[AssignedBouquet]) -> String {
    // live, VOD and series names, of the allow bouquets then the block ones
    let mut counts = [[0usize; 3]; 2];
    for bouquet in bouquets {
        let row = &mut counts[usize::from(bouquet.is_block())];
        for (index, kind) in Kind::ALL.into_iter().enumerate() {
            row[index] += bouquet.names(kind).len();
        }
    }
    let [[live, vod, series], [block_live, block_vod, block_series]] = counts;
    lang::trans(
        "Allow bouquets add :live live groups, :vod VOD groups and :series series categories. Block bouquets hide :block_live live groups, :block_vod VOD groups and :block_series series categories.",
        &[
            ("live", &live),
            ("vod", &vod),
            ("series", &series),
            ("block_live", &block_live),
            ("block_vod", &block_vod),
            ("block_series", &block_series),
        ],
    )
}

/// `bouquetLiveGroupSources()`: each live group the bouquets contribute, with their names.
fn bouquet_live_sources(bouquets: &[AssignedBouquet]) -> Vec<(String, Vec<String>)> {
    let mut sources: Vec<(String, Vec<String>)> = Vec::new();
    for bouquet in bouquets {
        for name in bouquet.names(Kind::Live) {
            match sources.iter_mut().find(|(known, _)| *known == name) {
                Some((_, bouquets)) => bouquets.push(bouquet.name.clone()),
                None => sources.push((name, vec![bouquet.name.clone()])),
            }
        }
    }
    sources
}

/// `buildLiveGroupSortItems()`: the saved order's names still selected, then the newly selected
/// ones in the playlists' own group order, each with its display label.
async fn live_order(
    ordered: &[String],
    selected: &[String],
    playlist_ids: &[i64],
) -> laravel::Result<Vec<(String, String)>> {
    let kept: Vec<String> = ordered.iter().filter(|name| selected.contains(name)).cloned().collect();
    let mut appended: Vec<String> = selected.iter().filter(|name| !kept.contains(name)).cloned().collect();
    if kept.is_empty() && appended.is_empty() {
        return Ok(Vec::new());
    }
    #[derive(db::FromRow)]
    struct GroupRow {
        name: Option<String>,
        name_internal: Option<String>,
        playlist_id: i64,
        sort_order: Option<f64>,
        custom: Option<bool>,
    }
    let mut labels: HashMap<String, String> = HashMap::new();
    let mut positions: HashMap<String, (usize, f64)> = HashMap::new();
    if !playlist_ids.is_empty() {
        let names: Vec<String> = kept.iter().chain(&appended).cloned().collect();
        // `sort_order` is a decimal column, read as a float to rank
        let groups: Vec<GroupRow> = db::table("groups")
            .select(["name", "name_internal", "playlist_id", "custom"])
            .add_select([db::raw!("CAST(sort_order AS double precision)").alias("sort_order")])
            .filter(
                col("playlist_id").is_in(playlist_ids.to_vec())
                    & col("type").eq("live")
                    & col("deleted_at").is_null()
                    & col("name_internal").is_in(names),
            )
            .order_by(col("sort_order").asc())
            .order_by(col("name").asc())
            .get()
            .await?;
        let custom = lang::trans("(custom)", &[]);
        for group in groups {
            let Some(internal) = group.name_internal else { continue };
            let name = group.name.unwrap_or_default();
            labels.entry(internal.clone()).or_insert_with(|| {
                if group.custom.unwrap_or(false) {
                    format!("{name} {custom}")
                } else {
                    name
                }
            });
            let rank = playlist_ids
                .iter()
                .position(|id| *id == group.playlist_id)
                .unwrap_or(usize::MAX);
            positions
                .entry(internal)
                .or_insert((rank, group.sort_order.unwrap_or_default()));
        }
    }
    let picked: Vec<String> = appended.clone();
    let unknown = (usize::MAX, f64::MAX);
    appended.sort_by(|a, b| {
        let (a_rank, a_sort) = positions.get(a).copied().unwrap_or(unknown);
        let (b_rank, b_sort) = positions.get(b).copied().unwrap_or(unknown);
        a_rank.cmp(&b_rank).then(a_sort.total_cmp(&b_sort)).then_with(|| {
            let index = |name: &String| picked.iter().position(|known| known == name);
            index(a).cmp(&index(b))
        })
    });
    Ok(kept
        .into_iter()
        .chain(appended)
        .map(|name| {
            let label = labels.get(&name).cloned().unwrap_or_else(|| name.clone());
            (name, label)
        })
        .collect())
}

/// `liveGroupSortSelectedNames()` over the stored selection, with the custom picks and the
/// allow bouquets' groups: every live group the order lists.
fn live_selected_names(selection: &[String], bouquets: &[AssignedBouquet]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in selection
        .iter()
        .cloned()
        .chain(bouquet_live_sources(bouquets).into_iter().map(|(name, _)| name))
    {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// The tab, with its values.
pub(super) async fn tab(alias: &AliasRow, user: &User) -> laravel::Result<Option<(FormTab, Vec<(String, Value)>)>> {
    let Some(source) = Source::of(alias, user.id).await? else {
        return Ok(None);
    };
    let filter = match &alias.group_filter {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    let bouquets = assigned(alias.id, user.id, &source).await?;
    let mut values: Vec<(String, Value)> = vec![(
        "bouquets".to_owned(),
        json!(
            bouquets
                .iter()
                .map(|bouquet| bouquet.id.to_string())
                .collect::<Vec<_>>()
        ),
    )];

    let mut bouquet_fields = vec![
        Field::multi_select("bouquets", "Assigned bouquets", bouquet_choices(user, &source).await?)
            .clearable("Are you sure you want to remove all assigned bouquets? Changes are saved when you save the alias.")
            .reorderable()
            .create_option(CreateOption::new(
                "Create bouquet",
                format!("/aliases/{}/bouquets", alias.id),
                vec![
                    Field::text("name", "Name"),
                    Field::textarea("description", "Description"),
                ],
            )
            .rules_from::<NewBouquet>())
            .column_span_full()
            .help("Channels are allowed if their group is in ANY assigned allow bouquet OR in the manual selections below. Groups in a block bouquet are always hidden, even when something else allows them."),
    ];
    if !bouquets.is_empty() {
        bouquet_fields.push(
            Field::callout(
                "bouquet_contributions",
                Some("Bouquet contributions"),
                contribution_summary(&bouquets),
                Tone::Info,
            )
            .column_span_full(),
        );
    }
    let mut sections = vec![FormSection::new(Some("Bouquets"), bouquet_fields)];
    match &source {
        Source::Merged(_) => sections.push(FormSection::new(
            None,
            vec![Field::callout(
                "what_you_can_select",
                Some("What you can select"),
                lang::trans("Groups and categories are listed per source playlist. A selection only allows that group from the playlist it was picked from, so a same-named group in another source stays filtered out unless you select it too.", &[]),
                Tone::Info,
            )],
        )),
        Source::Custom { .. } => sections.push(FormSection::new(
            None,
            vec![Field::callout(
                "what_you_can_select",
                Some("What you can select"),
                lang::trans("The lists below combine any groups you created in the custom playlist with the original source playlist groups.", &[]),
                Tone::Info,
            )],
        )),
        Source::Standard(_) => {}
    }

    let path = format!("{}/{}/filter", super::PATH, alias.id);
    for kind in Kind::ALL {
        let stored = filter.get(kind.key());
        let candidates = candidates(&source, kind).await?;
        let label_of = |value: &str| {
            candidates
                .iter()
                .find(|candidate| candidate.value == value)
                .map_or_else(|| value.to_owned(), |candidate| candidate.label.clone())
        };
        let mut custom_options = Vec::new();
        let picked: Vec<String> = match &source {
            Source::Merged(_) => selection_tokens(stored),
            Source::Standard(id) => {
                custom_options = custom_group_options(*id, kind).await?;
                let names = selection_names(stored);
                let custom_picks: Vec<String> = names
                    .iter()
                    .filter(|name| custom_options.iter().any(|option| &option.value == *name))
                    .cloned()
                    .collect();
                values.push((kind.custom_picks(), json!(custom_picks)));
                names.into_iter().filter(|name| !custom_picks.contains(name)).collect()
            }
            Source::Custom { .. } => selection_names(stored),
        };
        let labels: BTreeMap<String, String> = picked.iter().map(|value| (value.clone(), label_of(value))).collect();
        values.push((kind.key().to_owned(), json!(picked)));

        let (heading, label, help, button, search_heading, column) = match kind {
            Kind::Live => (
                "Live channel groups",
                "Allowed live groups",
                "Only live channels in these groups will be accessible. Leave empty to allow all live groups.",
                "Select live groups",
                "Search live groups",
                "Group Name",
            ),
            Kind::Vod => (
                "VOD groups",
                "Allowed VOD groups",
                "Only VOD channels in these groups will be accessible. Leave empty to allow all VOD groups.",
                "Select VOD groups",
                "Search VOD groups",
                "Group Name",
            ),
            Kind::Categories => (
                "Series categories",
                "Allowed series categories",
                "Only series in these categories will be accessible. Leave empty to allow all series categories.",
                "Select series categories",
                "Search series categories",
                "Category Name",
            ),
        };
        let question = match kind {
            Kind::Live => "Are you sure you want to clear all selected live groups?",
            Kind::Vod => "Are you sure you want to clear all selected VOD groups?",
            Kind::Categories => "Are you sure you want to clear all selected series categories?",
        };
        let mut fields = vec![
            Field::table_select(
                kind.key(),
                label,
                format!("{path}/{}", kind.slug()),
                vec![TableSelectColumn::new("name", column).sortable()],
                labels,
                button,
                search_heading,
            )
            .clearable(question)
            .column_span_full()
            .help(help),
        ];
        if !custom_options.is_empty() {
            let (label, help) = if kind == Kind::Categories {
                (
                    "Custom categories",
                    "Categories the provider did not supply. Series sitting in them are matched, wherever they came from.",
                )
            } else {
                (
                    "Custom groups",
                    "Groups you created yourself. Channels sitting in them are matched, wherever they came from.",
                )
            };
            fields.push(
                Field::multi_select(&kind.custom_picks(), label, custom_options)
                    .column_span_full()
                    .help(help),
            );
        }
        if kind == Kind::Live {
            let sort_custom = filter
                .get("sort_live_groups_custom")
                .is_some_and(crate::support::json::truthy);
            values.push(("sort_live_groups_custom".to_owned(), json!(sort_custom)));
            let ordered = selection_names(filter.get("live_group_order"));
            let selected = live_selected_names(&selection_names(stored), &bouquets);
            let order = live_order(&ordered, &selected, &source.live_playlist_ids().await?).await?;
            let sources = bouquet_live_sources(&bouquets);
            let options: Vec<Choice> = order
                .iter()
                .map(|(name, label)| {
                    let choice = Choice::new(name, label);
                    match sources.iter().find(|(known, _)| known == name) {
                        Some((_, bouquets)) => choice.description(&bouquets.join(", ")),
                        None => choice,
                    }
                })
                .collect();
            values.push((
                "live_group_order".to_owned(),
                json!(order.iter().map(|(name, _)| name).collect::<Vec<_>>()),
            ));
            fields.extend([
                Field::toggle("sort_live_groups_custom", "Sort groups in custom order")
                    .column_span_full()
                    .help("When enabled, the selected live groups are delivered to the client in the custom order set below, instead of inheriting the source playlist order."),
                Field::multi_select("live_group_order", "Group order", options)
                    .reorderable()
                    .visible_when("sort_live_groups_custom")
                    .column_span_full()
                    .help("Drag the groups into the order you want them delivered to the client. Includes groups from assigned bouquets.")
                    .note("Newly selected groups join the list when you save the alias."),
            ]);
        }
        sections.push(FormSection::new(Some(heading), fields));
    }

    Ok(Some((
        FormTab::new("channel_filter", "Channel Filter", sections).icon(Icon::Funnel),
        values,
    )))
}

/// The tab's fields, each sent only while it's drawn.
#[laravel::input]
#[validate(anyone)]
pub struct FilterForm {
    bouquets: Sometimes<Vec<String>>,
    selected_groups: Sometimes<Vec<String>>,
    selected_vod_groups: Sometimes<Vec<String>>,
    selected_categories: Sometimes<Vec<String>>,
    custom_group_picks_selected_groups: Sometimes<Vec<String>>,
    custom_group_picks_selected_vod_groups: Sometimes<Vec<String>>,
    custom_group_picks_selected_categories: Sometimes<Vec<String>>,
    sort_live_groups_custom: Sometimes<bool>,
    live_group_order: Sometimes<Vec<String>>,
}

impl FilterForm {
    fn picks(&self, kind: Kind) -> (&Sometimes<Vec<String>>, &Sometimes<Vec<String>>) {
        match kind {
            Kind::Live => (&self.selected_groups, &self.custom_group_picks_selected_groups),
            Kind::Vod => (&self.selected_vod_groups, &self.custom_group_picks_selected_vod_groups),
            Kind::Categories => (&self.selected_categories, &self.custom_group_picks_selected_categories),
        }
    }
}

/// What the tab saves: the alias's new `group_filter`, and its bouquets (`None` keeps them).
pub(super) struct Saved {
    pub group_filter: Option<Value>,
    pub bouquets: Option<Vec<i64>>,
}

/// `resetGroupFilter()`: a new target's names aren't the old one's, so its selections go.
fn reset(filter: &Option<Value>) -> Value {
    let mut map = match filter {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    for kind in Kind::ALL {
        map.insert(kind.key().to_owned(), json!([]));
    }
    map.insert("sort_live_groups_custom".to_owned(), json!(false));
    map.insert("live_group_order".to_owned(), json!([]));
    Value::Object(map)
}

/// The tab's values onto the alias: kept as sent for the alias's target (only what the target
/// offers), or cleared, with every bouquet, when the alias now points elsewhere.
pub(super) async fn prepare(
    before: &AliasRow,
    after: &AliasRow,
    user: &User,
    input: FilterForm,
) -> laravel::Result<Saved> {
    let retargeted = (before.playlist_id, before.custom_playlist_id, before.merged_playlist_id)
        != (after.playlist_id, after.custom_playlist_id, after.merged_playlist_id);
    if before.id == 0 {
        return Ok(Saved {
            group_filter: None,
            bouquets: None,
        });
    }
    if retargeted {
        return Ok(Saved {
            group_filter: Some(reset(&before.group_filter)),
            bouquets: Some(Vec::new()),
        });
    }
    let Some(source) = Source::of(after, user.id).await? else {
        return Ok(Saved {
            group_filter: None,
            bouquets: None,
        });
    };

    // `assignedBouquets()`: the picks the target offers, in the order they were picked
    let bouquets = match &input.bouquets {
        Sometimes::Present(picked) => {
            let offered = bouquet_choices(user, &source).await?;
            let mut ids: Vec<i64> = Vec::new();
            for id in picked {
                if offered.iter().any(|choice| &choice.value == id)
                    && let Ok(id) = id.parse()
                    && !ids.contains(&id)
                {
                    ids.push(id);
                }
            }
            Some(ids)
        }
        Sometimes::Missing => None,
    };

    let mut filter = match &before.group_filter {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    let mut live_names: Option<Vec<String>> = None;
    for kind in Kind::ALL {
        let (picks, custom) = input.picks(kind);
        let Sometimes::Present(picks) = picks else { continue };
        let offered: Vec<String> = candidates(&source, kind)
            .await?
            .into_iter()
            .map(|candidate| candidate.value)
            .collect();
        let mut chosen: Vec<String> = Vec::new();
        for value in picks {
            if offered.contains(value) && !chosen.contains(value) {
                chosen.push(value.clone());
            }
        }
        // `withCustomPicks()`: a standard playlist's own groups join its provider picks
        if let (Source::Standard(id), Sometimes::Present(custom)) = (&source, custom) {
            let options = custom_group_options(*id, kind).await?;
            for value in custom {
                if options.iter().any(|option| &option.value == value) && !chosen.contains(value) {
                    chosen.push(value.clone());
                }
            }
        }
        let stored: Value = match &source {
            Source::Merged(_) => Value::Array(chosen.iter().filter_map(|token| token_pair(token)).collect()),
            _ => json!(chosen),
        };
        if kind == Kind::Live {
            live_names = Some(selection_names(Some(&stored)));
        }
        filter.insert(kind.key().to_owned(), stored);
    }
    if let Sometimes::Present(on) = input.sort_live_groups_custom {
        filter.insert("sort_live_groups_custom".to_owned(), json!(on));
    }

    // The order follows the selection and the allow bouquets (`syncLiveGroupSortItems()`)
    let posted_order = match &input.live_group_order {
        Sometimes::Present(order) => order.clone(),
        Sometimes::Missing => selection_names(filter.get("live_group_order")),
    };
    let live_names = live_names.unwrap_or_else(|| selection_names(filter.get(Kind::Live.key())));
    let assigned_now: Vec<AssignedBouquet> = match &bouquets {
        Some(ids) => {
            let (column, target) = source.bouquet_target();
            let found: Vec<AssignedBouquet> = db::table("bouquets")
                .select(["id", "name", "kind", "group_selections"])
                .filter(col("id").is_in(ids.clone()) & col("user_id").eq(user.id) & col(column).eq(target))
                .get()
                .await?;
            ids.iter()
                .filter_map(|id| found.iter().find(|bouquet| bouquet.id == *id).cloned())
                .collect()
        }
        None => assigned(before.id, user.id, &source).await?,
    };
    let selected = live_selected_names(&live_names, &assigned_now);
    let order = live_order(&posted_order, &selected, &source.live_playlist_ids().await?).await?;
    filter.insert(
        "live_group_order".to_owned(),
        json!(order.into_iter().map(|(name, _)| name).collect::<Vec<_>>()),
    );

    Ok(Saved {
        group_filter: Some(Value::Object(filter)),
        bouquets,
    })
}

/// `$record->bouquets()->sync($ids)`: the others detached, the new ones attached in the order
/// they were picked. Each change clears the alias's cached guide (`BouquetPlaylistAlias`).
pub(super) async fn sync_bouquets(alias_id: i64, ids: &[i64]) -> laravel::Result<()> {
    let current: Vec<i64> = db::table("bouquet_playlist_alias")
        .filter(col("playlist_alias_id").eq(alias_id))
        .order_by(col("id").asc())
        .pluck("bouquet_id")
        .await?;
    let detached: Vec<i64> = current.iter().filter(|id| !ids.contains(id)).copied().collect();
    let attached: Vec<i64> = ids.iter().filter(|id| !current.contains(id)).copied().collect();
    if !detached.is_empty() {
        db::table("bouquet_playlist_alias")
            .filter(col("playlist_alias_id").eq(alias_id) & col("bouquet_id").is_in(detached.clone()))
            .delete()
            .await?;
    }
    for bouquet in &attached {
        db::table("bouquet_playlist_alias")
            .insert(
                Values::new()
                    .set("bouquet_id", *bouquet)
                    .set("playlist_alias_id", alias_id),
            )
            .await?;
    }
    if !detached.is_empty() || !attached.is_empty() {
        crate::playlist::output::epg::bulk_delete_cache_files(&[(super::TABLE, &[alias_id])]).await?;
    }
    Ok(())
}

#[laravel::input]
#[validate(anyone)]
pub struct NewBouquet {
    #[validate(required, max_length(255), label = "Name")]
    name: String,
    description: Option<String>,
}

/// A bouquet made from the bouquets select (`createOptionUsing()`), on the alias's target, as
/// the select's new option.
pub async fn create_bouquet(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<NewBouquet>,
) -> laravel::Result<Json<CreatedOption>> {
    let alias = super::find(&user, id).await?;
    let source = Source::of(&alias, user.id).await?.or_abort(404)?;
    let (column, target) = source.bouquet_target();
    let now = crate::http::handlers::ui::resource::list::fresh_timestamp().await?;
    let description = input.description.filter(|description| !description.trim().is_empty());
    let bouquet: i64 = db::table("bouquets")
        .insert_get_id(
            Values::new()
                .set("user_id", user.id)
                .set(column, target)
                .set("name", input.name.as_str())
                .set("description", description)
                .set("created_at", now)
                .set("updated_at", now),
            "id",
        )
        .await?;
    Ok(Json(CreatedOption {
        option: Choice::new(&bouquet.to_string(), &input.name),
        title: lang::get("Bouquet created"),
        description: Some(lang::get("Select its groups under Playlist Bouquets.")),
    }))
}
