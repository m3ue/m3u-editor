//! The categories' series actions (`CategoryResource::table()`'s row menu and bulk actions):
//! Add to Custom Playlist and Add to Bouquet, Manage Categories and Add to Merged Category
//! (`MergedGroupService`), Move Series to Category, Sort by Date (`SortSeriesByDateAction`),
//! the TMDB and metadata actions, the .strm sync, and the series' switches.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::col;
use laravel::prelude::*;

use super::{PATH, find, owned, selected};
use crate::http::handlers::ui::content::add_to::{self, BouquetForm, CategoriesQuery, CustomPlaylistForm, Item};
use crate::http::handlers::ui::content::tmdb;
use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp};
use crate::http::handlers::ui::resource::{
    Action, Choice, Field, Icon, Picked, TableSelectColumn, TableSelectPage, TableSelectQuery, TableSelectRow, toast,
};
use crate::jobs::{ProcessSeriesMetadata, RunFollowUps};
use crate::models::{Category, User};
use crate::playlist::bouquets::Named;
use crate::playlist::categories as category_actions;
use crate::playlist::follow_ups::{FollowUp, StrmScope};
use crate::playlist::rules;
use crate::support::lang;

const RECLASSIFY_ONE: &str = "Reclassify this playlist's Series categories to TMDB genres now? Series in non-genre-matching categories will be moved to Uncategorized. Categories protected by an Auto-Add to Custom Playlist rule are skipped.";
const RECLASSIFY_SELECTED: &str = "Reclassify the selected playlists' Series categories to TMDB genres now? Series in non-genre-matching categories will be moved to Uncategorized. Categories protected by an Auto-Add to Custom Playlist rule are skipped.";
const PROCESS: &str = "Process series for selected category now? Only enabled series will be processed. This will fetch all episodes and seasons for the category series. This may take a while depending on the number of series in the category.";

/// `SortSeriesByDateAction::schema()`.
fn sort_date_action(url: String, description: &str) -> Action {
    Action::post("sort_release_date", "Sort by Date", url)
        .icon(Icon::CalendarDays)
        .confirm("Sort by Date", Some(description), "Confirm")
        .field(
            Field::select(
                "column",
                "Sort By",
                [
                    ("release_date".to_owned(), "Release Date".to_owned()),
                    ("recent_activity".to_owned(), "Most Recent Activity".to_owned()),
                ],
            )
            .default("release_date")
            .help("Most Recent Activity orders series by their latest released episode, falling back to the series release date."),
        )
        .field(
            Field::select(
                "sort",
                "Sort Order",
                [
                    ("DESC".to_owned(), "Newest first (2026 to 1950)".to_owned()),
                    ("ASC".to_owned(), "Oldest first (1950 to 2026)".to_owned()),
                ],
            )
            .default("DESC"),
        )
        .rules_from::<SortDateForm>()
}

fn process_action(url: String) -> Action {
    Action::post("process", "Fetch Provider Metadata", url)
        .icon(Icon::Download)
        .confirm("Fetch Provider Metadata", Some(PROCESS), "Yes, process now")
}

fn sync_action(url: String, description: &str) -> Action {
    Action::post("sync", "Sync Series .strm files", url)
        .icon(Icon::FileDown)
        .confirm("Sync Series .strm files", Some(description), "Yes, sync now")
}

fn series_switches(url: &str) -> [Action; 2] {
    [
        Action::post("enable", "Enable Category Series", format!("{url}/enable-series"))
            .icon(Icon::CircleCheck)
            .confirm(
                "Enable Category Series",
                Some("Enable the selected category series now?"),
                "Yes, enable now",
            ),
        Action::post("disable", "Disable Category Series", format!("{url}/disable-series"))
            .icon(Icon::CircleX)
            .confirm(
                "Disable Category Series",
                Some("Disable the selected category series now?"),
                "Yes, disable now",
            ),
    ]
}

/// The row's menu (`recordActions()`'s `ActionGroup`). Manage Categories is drawn per merged
/// row by [`manage_children_action`], and Move Series to Category per row by [`move_action`].
pub(super) async fn row_actions(user: &User) -> laravel::Result<Vec<Action>> {
    let one = format!("{PATH}/{{key}}");
    let mut menu = vec![
        add_to::custom_playlist_action(
            user,
            format!("{one}/custom-playlist"),
            &format!("{PATH}/custom-playlist-categories"),
            Item::Series,
            false,
        )
        .await?,
        add_to::bouquet_action(user, format!("{one}/bouquet"), "Add this group to the chosen bouquet.").await?,
        Action::post("manage_children", "Manage Categories", format!("{one}/children")).icon(Icon::SquarePlus),
        Action::post("move", "Move Series to Category", format!("{one}/move")).icon(Icon::ArrowLeftRight),
        sort_date_action(
            format!("{one}/sort-date"),
            "Sort all series in this category by date? This will update the sort order.",
        ),
        tmdb::reclassify_action(format!("{one}/reclassify"), RECLASSIFY_ONE),
        process_action(format!("{one}/process")),
        tmdb::fetch_action(format!("{one}/fetch-tmdb"), tmdb::Kind::Series),
        sync_action(
            format!("{one}/sync-strm"),
            "Sync selected category series .strm files now? This will generate .strm files for the enabled series at the path set for the series.",
        ),
    ];
    menu.extend(series_switches(&one));
    Ok(menu)
}

/// The bulk series actions, before the categories' own.
pub(super) async fn bulk_actions(user: &User) -> laravel::Result<Vec<Action>> {
    let mut actions = vec![
        add_to::custom_playlist_action(
            user,
            format!("{PATH}/custom-playlist"),
            &format!("{PATH}/custom-playlist-categories"),
            Item::Series,
            true,
        )
        .await?,
        add_to::bouquet_action(
            user,
            format!("{PATH}/bouquet"),
            "Add the selected group(s) to the chosen bouquet.",
        )
        .await?,
        Action::post("move", "Move Series to Category", format!("{PATH}/move"))
            .icon(Icon::ArrowLeftRight)
            .confirm(
                "Move Series to Category",
                Some("Move the category series to another category."),
                "Move now",
            )
            .field(
                Field::search_select(
                    "category",
                    "Category",
                    format!("{PATH}/move-targets"),
                    &[],
                    BTreeMap::new(),
                )
                .single()
                .help("Select the category you would like to move the series to."),
            )
            .rules_from::<MoveForm>(),
        Action::post(
            "add_to_merged_category",
            "Add to Merged Category",
            format!("{PATH}/merged-category"),
        )
        .icon(Icon::LayoutGrid)
        .confirm(
            "Add to Merged Category",
            Some("Categories from a different playlist than the merged category are skipped. Series are not affected."),
            "Confirm",
        )
        .field(Field::select(
            "merged_category_id",
            "Merged Category",
            merged_categories(user).await?,
        ))
        .rules_from::<MergedCategoryForm>(),
        sort_date_action(
            format!("{PATH}/sort-date"),
            "Sort all series in the selected categories by date? This will update the sort order.",
        ),
        tmdb::reclassify_action(format!("{PATH}/reclassify"), RECLASSIFY_SELECTED),
        process_action(format!("{PATH}/process")),
        tmdb::fetch_action(format!("{PATH}/fetch-tmdb"), tmdb::Kind::Series),
        sync_action(
            format!("{PATH}/sync-strm"),
            "Sync selected category series .strm files now? This will generate .strm files for the selected series at the path set for the series.",
        ),
    ];
    actions.extend(series_switches(PATH));
    Ok(actions)
}

/// The user's merged categories, labeled "name (playlist)".
async fn merged_categories(user: &User) -> laravel::Result<Vec<(String, String)>> {
    Ok(owned(user)
        .filter(Category::is_merged.eq(true))
        .with(Category::playlist)
        .order_by(Category::id.asc())
        .get()
        .await?
        .into_iter()
        .map(|category| {
            let playlist = category
                .playlist
                .as_ref()
                .map(|playlist| playlist.name.clone())
                .unwrap_or_default();
            (
                category.id.to_string(),
                format!("{} ({playlist})", category.name.clone().unwrap_or_default()),
            )
        })
        .collect())
}

/// The category, or the selected categories (in the order picked).
async fn targets(user: &User, id: Option<i64>, keys: &[String]) -> laravel::Result<Vec<Category>> {
    Ok(match id {
        Some(id) => vec![find(user, id).await?],
        None => {
            let mut categories = selected(user, keys).await?;
            categories.sort_by_key(|category| keys.iter().position(|key| *key == category.id.to_string()));
            categories
        }
    })
}

fn ids(categories: &[Category]) -> Vec<i64> {
    categories.iter().map(|category| category.id).collect()
}

// Add to Custom Playlist and Add to Bouquet

async fn custom_playlist(user: &User, id: Option<i64>, input: &CustomPlaylistForm) -> laravel::Result<Redirect> {
    let categories = targets(user, id, &input.keys).await?;
    laravel::abort_if(categories.is_empty(), 404)?;
    add_to::add_to_custom_playlist(user, input, ids(&categories), Item::Series).await
}

pub async fn custom_playlist_one(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<CustomPlaylistForm>,
) -> laravel::Result<Redirect> {
    custom_playlist(&user, Some(id), &input).await
}

pub async fn custom_playlist_selected(
    user: Authenticated<User>,
    Valid(input): Valid<CustomPlaylistForm>,
) -> laravel::Result<Redirect> {
    custom_playlist(&user, None, &input).await
}

pub async fn custom_playlist_categories(
    user: Authenticated<User>,
    Query(query): Query<CategoriesQuery>,
) -> laravel::Result<Json<Vec<Choice>>> {
    Ok(Json(add_to::categories(&user, &query, Item::Series).await?))
}

async fn bouquet(user: &User, id: Option<i64>, input: &BouquetForm) -> laravel::Result<Redirect> {
    let categories = targets(user, id, &input.keys).await?;
    laravel::abort_if(categories.is_empty(), 404)?;
    let records = categories
        .into_iter()
        .map(|category| Named {
            playlist_id: category.playlist_id,
            name: category.name_internal.or(category.name),
        })
        .collect();
    add_to::add_to_bouquet(user, input, "category", records).await
}

pub async fn bouquet_one(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<BouquetForm>,
) -> laravel::Result<Redirect> {
    bouquet(&user, Some(id), &input).await
}

pub async fn bouquet_selected(
    user: Authenticated<User>,
    Valid(input): Valid<BouquetForm>,
) -> laravel::Result<Redirect> {
    bouquet(&user, None, &input).await
}

// Manage Categories and Add to Merged Category

/// "Manage Categories" for a merged category: its children picked from its playlist's.
pub(super) async fn manage_children_action(category: &Category) -> laravel::Result<(Action, Vec<String>)> {
    let children = Category::query()
        .filter(Category::parent_id.eq(category.id))
        .order_by(Category::id.asc())
        .get()
        .await?;
    let picked: Vec<String> = children.iter().map(|child| child.id.to_string()).collect();
    let labels: BTreeMap<String, String> = children
        .into_iter()
        .map(|child| (child.id.to_string(), child.name.unwrap_or_default()))
        .collect();
    let action = Action::post(
        "manage_children",
        "Manage Categories",
        format!("{PATH}/{}/children", category.id),
    )
    .icon(Icon::SquarePlus)
    .confirm("Manage Categories", None, "Save")
    .field(Field::table_select(
        "children",
        "Categories to merge",
        format!("{PATH}/{}/children-table", category.id),
        vec![
            TableSelectColumn::new("name", "Category").sortable(),
            TableSelectColumn::new("series_count", "Series").sortable(),
            TableSelectColumn::new("parent", "Currently merged into"),
        ],
        labels,
        "Select categories",
        "Search categories",
    ));
    Ok((action, picked))
}

/// `MergedCategoryChildrenTable`: the merged category's candidate children, every non-merged
/// category on its playlist, searched by name or default name.
pub async fn children_table(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(query): Valid<TableSelectQuery>,
) -> laravel::Result<Json<TableSelectPage>> {
    let merged = find(&user, id).await?;
    let mut builder = owned(&user)
        .filter(Category::is_merged.eq(false))
        .with(Category::parent)
        .with_count(Category::series);
    if let Some(playlist_id) = merged.playlist_id {
        builder = builder.filter(Category::playlist_id.eq(playlist_id));
    }
    if let Some(search) = query.search() {
        builder = builder.filter(col("name").contains(search) | col("name_internal").contains(search));
    }
    let picked: Vec<i64> = query.picked.iter().filter_map(|id| id.parse().ok()).collect();
    builder = match query.picked() {
        Picked::Only => builder.filter(Category::id.is_in(picked)),
        Picked::Not => builder.filter(Category::id.is_not_in(picked)),
        Picked::All => builder,
    };
    builder = match (query.sort_by(&["name", "series_count"]), query.descending) {
        (Some("series_count"), false) => builder.order_by(Category::series.count().asc()),
        (Some("series_count"), true) => builder.order_by(Category::series.count().desc()),
        (_, true) if query.sort.is_some() => builder.order_by(Category::name.desc()),
        _ => builder.order_by(Category::name.asc()),
    };
    let page = builder
        .order_by(Category::id.asc())
        .paginate(query.per_page())
        .page(Some(query.page))
        .await?;
    let total = page.total() as u64;
    let rows = page
        .into_items()
        .into_iter()
        .map(|category| {
            let name = category
                .name
                .clone()
                .filter(|name| !name.is_empty())
                .or_else(|| category.name_internal.clone())
                .unwrap_or_default();
            let parent = category
                .parent
                .as_ref()
                .and_then(|parent| parent.name.clone())
                .unwrap_or_else(|| lang::get("Not merged"));
            TableSelectRow {
                value: category.id.to_string(),
                label: name.clone(),
                cells: BTreeMap::from([
                    ("name".to_owned(), name),
                    ("series_count".to_owned(), category.series.count().to_string()),
                    ("parent".to_owned(), parent),
                ]),
            }
        })
        .collect();
    Ok(Json(TableSelectPage { rows, total }))
}

/// What "Manage Categories" posts.
#[laravel::input]
#[validate(anyone)]
pub struct ChildrenForm {
    #[serde(default)]
    children: Vec<String>,
}

pub async fn manage_children(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ChildrenForm>,
) -> laravel::Result<Redirect> {
    let merged = find(&user, id).await?;
    laravel::abort_unless(merged.is_merged, 404)?;
    let children: Vec<i64> = input.children.iter().filter_map(|id| id.parse().ok()).collect();
    let count = category_actions::merge_children(&merged, &children, true, fresh_timestamp().await?).await?;
    let name = merged.name.unwrap_or_default();
    toast(
        "success",
        "Merged category updated",
        Some(&lang::choice(
            ":count category merged into :name|:count categories merged into :name",
            count,
            &[("count", &count), ("name", &name)],
        )),
    )?;
    Ok(Redirect::back())
}

/// What "Add to Merged Category" posts.
#[laravel::input]
#[validate(anyone)]
pub struct MergedCategoryForm {
    #[validate(required)]
    keys: Vec<String>,
    #[validate(required, label = "Merged Category")]
    merged_category_id: String,
}

pub async fn add_to_merged_category(
    user: Authenticated<User>,
    Valid(input): Valid<MergedCategoryForm>,
) -> laravel::Result<Redirect> {
    let id: i64 = input.merged_category_id.parse().map_err(|_| laravel::abort(404))?;
    let merged = find(&user, id).await?;
    let children = ids(&selected(&user, &input.keys).await?);
    let count = category_actions::merge_children(&merged, &children, false, fresh_timestamp().await?).await?;
    let name = merged.name.unwrap_or_default();
    toast(
        "success",
        "Added to merged category",
        Some(&lang::choice(
            ":name now merges :count category|:name now merges :count categories",
            count,
            &[("name", &name), ("count", &count)],
        )),
    )?;
    Ok(Redirect::back())
}

// Move Series to Category

/// "Move Series to Category" for one category: its playlist's other categories, searched.
pub(super) fn move_action(category: &Category) -> Action {
    Action::post(
        "move",
        "Move Series to Category",
        format!("{PATH}/{}/move", category.id),
    )
    .icon(Icon::ArrowLeftRight)
    .confirm(
        "Move Series to Category",
        Some("Move the series to another category."),
        "Move now",
    )
    .field(
        Field::search_select(
            "category",
            "Category",
            format!("{PATH}/{}/move-targets", category.id),
            &[],
            BTreeMap::new(),
        )
        .single()
        .help("Select the category you would like to move the series to."),
    )
    .rules_from::<MoveForm>()
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct TargetSearch {
    pub(in crate::http::handlers::ui::content) search: Option<String>,
}

/// The categories the series may move to (`assignableTarget()`): the user's non-merged ones,
/// on `playlist` when it's one category's (labeled by name), else on any (labeled "name
/// (playlist)").
pub(in crate::http::handlers::ui::content) async fn move_targets_for(
    user: &User,
    playlist_id: Option<i64>,
    search: Option<&str>,
) -> laravel::Result<Vec<Choice>> {
    let mut query = owned(user)
        .filter(Category::is_merged.eq(false))
        .with(Category::playlist)
        .order_by(Category::name.asc())
        .limit(50);
    if let Some(playlist_id) = playlist_id {
        query = query.filter(Category::playlist_id.eq(playlist_id));
    }
    if let Some(search) = search.map(str::trim).filter(|search| !search.is_empty()) {
        query = query.filter(col("name").contains(search));
    }
    Ok(query
        .get()
        .await?
        .into_iter()
        .map(|category| {
            let name = category.name.clone().unwrap_or_default();
            let label = match (playlist_id, category.playlist.as_ref()) {
                (None, Some(playlist)) => format!("{name} ({})", playlist.name),
                _ => name,
            };
            Choice::new(&category.id.to_string(), &label)
        })
        .collect())
}

pub async fn move_targets(
    user: Authenticated<User>,
    Query(query): Query<TargetSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    Ok(Json(move_targets_for(&user, None, query.search.as_deref()).await?))
}

pub async fn category_move_targets(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<TargetSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let category = find(&user, id).await?;
    Ok(Json(
        move_targets_for(&user, category.playlist_id.or(Some(0)), query.search.as_deref()).await?,
    ))
}

/// What "Move Series to Category" posts.
#[laravel::input]
#[validate(anyone)]
pub struct MoveForm {
    #[serde(default)]
    keys: Vec<String>,
    #[validate(required, min_items(1), label = "Category")]
    category: Vec<String>,
}

async fn move_series(user: &User, id: Option<i64>, input: &MoveForm) -> laravel::Result<Redirect> {
    let sources = targets(user, id, &input.keys).await?;
    let target_id: i64 = input.category[0].parse().map_err(|_| laravel::abort(404))?;
    let target = owned(user)
        .filter(Category::id.eq(target_id) & Category::is_merged.eq(false))
        .first()
        .await?
        .or_abort(404)?;
    let skipped = category_actions::move_category_series(&sources, &target, fresh_timestamp().await?).await?;
    for category in skipped {
        // `moveSeries()`'s warning, worded as PHP's
        toast(
            "warning",
            "Warning",
            Some(&format!(
                r#"Cannot move "{}" to "{}" as they belong to different playlists."#,
                target.name.clone().unwrap_or_default(),
                category.name.clone().unwrap_or_default()
            )),
        )?;
    }
    let body = if id.is_some() {
        "The series have been moved to the chosen category."
    } else {
        "The category series have been moved to the chosen category."
    };
    toast("success", "Series moved to category", Some(&lang::get(body)))?;
    Ok(Redirect::back())
}

pub async fn move_one(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<MoveForm>,
) -> laravel::Result<Redirect> {
    move_series(&user, Some(id), &input).await
}

pub async fn move_selected(user: Authenticated<User>, Valid(input): Valid<MoveForm>) -> laravel::Result<Redirect> {
    move_series(&user, None, &input).await
}

// Sort by Date

/// What "Sort by Date" posts.
#[laravel::input]
#[validate(anyone)]
pub struct SortDateForm {
    #[serde(default)]
    keys: Vec<String>,
    #[validate(required, one_of(["release_date", "recent_activity"]), label = "Sort By")]
    column: String,
    #[validate(required, one_of(["ASC", "DESC"]), label = "Sort Order")]
    sort: String,
}

async fn sort_date(user: &User, id: Option<i64>, input: &SortDateForm) -> laravel::Result<Redirect> {
    for category in targets(user, id, &input.keys).await? {
        rules::sort_category_series(category.id, &input.sort, &input.column).await?;
    }
    let recent = input.column == "recent_activity";
    let title = if recent {
        "Series Sorted by Most Recent Activity"
    } else {
        "Series Sorted by Release Date"
    };
    let body = match (id.is_some(), recent) {
        (true, true) => "The series in this category have been sorted by most recent activity.",
        (true, false) => "The series in this category have been sorted by release date.",
        (false, true) => "The series in the selected categories have been sorted by most recent activity.",
        (false, false) => "The series in the selected categories have been sorted by release date.",
    };
    toast("success", title, Some(&lang::get(body)))?;
    Ok(Redirect::back())
}

pub async fn sort_date_one(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<SortDateForm>,
) -> laravel::Result<Redirect> {
    sort_date(&user, Some(id), &input).await
}

pub async fn sort_date_selected(
    user: Authenticated<User>,
    Valid(input): Valid<SortDateForm>,
) -> laravel::Result<Redirect> {
    sort_date(&user, None, &input).await
}

// The metadata actions

/// What the metadata actions post: the selection, for the bulk ones, and the overwrite toggle.
#[laravel::input]
#[validate(anyone)]
pub struct SeriesForm {
    #[serde(default)]
    keys: Vec<String>,
    #[serde(default)]
    overwrite_existing: bool,
}

/// "Reclassify to TMDB Genres": the categories' playlists, each once.
async fn reclassify(user: &User, id: Option<i64>, input: &SeriesForm) -> laravel::Result<Redirect> {
    let categories = targets(user, id, &input.keys).await?;
    let playlists = categories.iter().filter_map(|category| category.playlist_id).collect();
    tmdb::reclassify(user, playlists, tmdb::Kind::Series).await?;
    Ok(Redirect::back())
}

pub async fn reclassify_one(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<SeriesForm>,
) -> laravel::Result<Redirect> {
    reclassify(&user, Some(id), &input).await
}

pub async fn reclassify_selected(
    user: Authenticated<User>,
    Valid(input): Valid<SeriesForm>,
) -> laravel::Result<Redirect> {
    reclassify(&user, None, &input).await
}

/// "Fetch Provider Metadata" (`ProcessSeries`): the categories' enabled series fetched again.
async fn process(user: &User, id: Option<i64>, input: &SeriesForm) -> laravel::Result<Redirect> {
    let categories = targets(user, id, &input.keys).await?;
    let series = category_actions::enabled_series(&ids(&categories)).await?;
    if !series.is_empty() {
        ProcessSeriesMetadata {
            series_ids: Some(series),
            playlist_id: None,
            all_playlists: false,
            user_id: None,
            notify: true,
            overwrite_existing: false,
            sync_stream_files: Some(true),
            import: false,
        }
        .dispatch()
        .await?;
    }
    toast(
        "success",
        "Series are being processed",
        Some(&lang::get("You will be notified once complete.")),
    )?;
    Ok(Redirect::back())
}

pub async fn process_one(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<SeriesForm>,
) -> laravel::Result<Redirect> {
    process(&user, Some(id), &input).await
}

pub async fn process_selected(user: Authenticated<User>, Valid(input): Valid<SeriesForm>) -> laravel::Result<Redirect> {
    process(&user, None, &input).await
}

/// "Fetch TMDB Metadata" for the categories.
async fn fetch_tmdb(user: &User, id: Option<i64>, input: &SeriesForm) -> laravel::Result<Redirect> {
    let categories = targets(user, id, &input.keys).await?;
    tmdb::fetch(user, ids(&categories), tmdb::Kind::Series, input.overwrite_existing).await?;
    Ok(Redirect::back())
}

pub async fn fetch_tmdb_one(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<SeriesForm>,
) -> laravel::Result<Redirect> {
    fetch_tmdb(&user, Some(id), &input).await
}

pub async fn fetch_tmdb_selected(
    user: Authenticated<User>,
    Valid(input): Valid<SeriesForm>,
) -> laravel::Result<Redirect> {
    fetch_tmdb(&user, None, &input).await
}

/// "Sync Series .strm files" (`SyncSeriesStrm`): the categories' enabled series' files written.
async fn sync_strm(user: &User, id: Option<i64>, input: &SeriesForm) -> laravel::Result<Redirect> {
    let categories = targets(user, id, &input.keys).await?;
    let series = category_actions::enabled_series(&ids(&categories)).await?;
    if !series.is_empty() {
        RunFollowUps {
            steps: vec![FollowUp::SeriesStrm(StrmScope {
                ids: Some(series),
                notify: true,
                ..StrmScope::default()
            })],
        }
        .dispatch()
        .await?;
    }
    toast(
        "success",
        ".strm files are being synced for selected category series. Only enabled series will be synced.",
        Some(&lang::get("You will be notified once complete.")),
    )?;
    Ok(Redirect::back())
}

pub async fn sync_strm_one(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<SeriesForm>,
) -> laravel::Result<Redirect> {
    sync_strm(&user, Some(id), &input).await
}

pub async fn sync_strm_selected(
    user: Authenticated<User>,
    Valid(input): Valid<SeriesForm>,
) -> laravel::Result<Redirect> {
    sync_strm(&user, None, &input).await
}

// The series' switches

async fn series_enabled(user: &User, id: Option<i64>, keys: &[String], enabled: bool) -> laravel::Result<Redirect> {
    let categories = targets(user, id, keys).await?;
    category_actions::set_series_enabled(&ids(&categories), enabled, fresh_timestamp().await?).await?;
    let (title, body) = if enabled {
        (
            "Selected category series enabled",
            "The selected category series have been enabled.",
        )
    } else {
        (
            "Selected category series disabled",
            "The selected category series have been disabled.",
        )
    };
    toast("success", title, Some(&lang::get(body)))?;
    Ok(Redirect::back())
}

pub async fn enable_series_one(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    series_enabled(&user, Some(id), &[], true).await
}

pub async fn disable_series_one(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    series_enabled(&user, Some(id), &[], false).await
}

pub async fn enable_series_selected(
    user: Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    series_enabled(&user, None, &input.keys, true).await
}

pub async fn disable_series_selected(
    user: Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    series_enabled(&user, None, &input.keys, false).await
}
