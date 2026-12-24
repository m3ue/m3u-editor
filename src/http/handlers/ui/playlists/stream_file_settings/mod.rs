//! Stream File Settings (`StreamFileSettingResource`): the user's .strm file profiles for VOD
//! and series, with their assignment counts, the Enabled switch, Copy to User and the deletes.
//! The create and edit form, with its path preview, is in `form`.

mod form;

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel_rust_wayfinder::Page;
use serde_json::json;

use crate::http::handlers::ui::resource::list::Selected;
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, Row, Table, TableFilter, Tone, Variant, toast,
};
use crate::models::{StreamFileSetting, User};
use crate::support::app_time;
use crate::support::settings::GeneralSettings;
use laravel::lang;

/// The settings' pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/stream-file-settings", index);
    route.post("/stream-file-settings", form::store);
    route.delete("/stream-file-settings", destroy_selected);
    route.get("/stream-file-settings/create", form::create);
    route.get("/stream-file-settings/preview", form::preview);
    route.get("/stream-file-settings/{record}/edit", form::edit);
    route.put("/stream-file-settings/{record}", form::update);
    route.delete("/stream-file-settings/{record}", destroy);
    route.put("/stream-file-settings/{record}/flags", flags);
    route.post("/stream-file-settings/{record}/copy", copy_to_users);
}

/// The columns the search box reads.
const SEARCHABLE: &[&str] = &["name"];

/// The settings.
#[derive(Page)]
#[page("stream-file-settings/Index")]
pub struct Index {
    table: Table,
}

/// `canAccess()`: users who may use stream file sync.
pub(in crate::http::handlers::ui) fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.has_permission("use_stream_file_sync"), 403)
}

/// The user's settings (`getTableQuery()`).
fn owned(user: &User) -> db::Builder<StreamFileSetting> {
    StreamFileSetting::query().filter(StreamFileSetting::user_id.eq(user.id))
}

/// A setting of the user's.
async fn find(user: &User, id: i64) -> laravel::Result<StreamFileSetting> {
    owned(user).find(id).await?.or_abort(404)
}

/// The editor's wall clock, as a `timestamp(0)` column holds it.
async fn now() -> laravel::Result<laravel::time::civil::DateTime> {
    let timezone = GeneralSettings::load().await?.timezone();
    Ok(app_time::column(app_time::instant(), &timezone))
}

/// The table's query, with its filter.
#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct SettingQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(db::FromRow)]
struct Assigned {
    stream_file_setting_id: i64,
    total: i64,
}

/// `withCount()` of one relation: the settings' rows in `table`, by setting.
async fn counts(table: &str, ids: &[i64]) -> laravel::Result<HashMap<i64, i64>> {
    let rows: Vec<Assigned> = db::table(table)
        .filter(col("stream_file_setting_id").is_in(ids.to_vec()))
        .group_by(["stream_file_setting_id"])
        .select(["stream_file_setting_id"])
        .add_select([col("id").count().alias("total")])
        .get()
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.stream_file_setting_id, row.total))
        .collect())
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<SettingQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let kinds = vec![Choice::new("series", "Series"), Choice::new("vod", "VOD")];
    let filters = vec![TableFilter::new("type", "Type", kinds, query.kind.clone())];
    let mut builder = owned(&user);
    if let Some(kind) = filters[0].value.clone() {
        builder = builder.filter(StreamFileSetting::kind.eq(kind));
    }
    let table_query = resource::TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone(),
        direction: query.direction,
        page: query.page,
    };
    let (settings, sort, pagination) =
        resource::paginate(builder, &table_query, SEARCHABLE, &["name", "type"], "id").await?;
    let ids: Vec<i64> = settings.iter().map(|setting| setting.id).collect();
    let series = counts("series", &ids).await?;
    let channels = counts("channels", &ids).await?;
    let groups = counts("groups", &ids).await?;
    let categories = counts("categories", &ids).await?;
    let mut actions = vec!["delete", "edit"];
    if user.is_admin {
        actions.push("copy");
    }
    let rows = settings
        .into_iter()
        .map(|setting| {
            let count = |counts: &HashMap<i64, i64>| counts.get(&setting.id).copied().unwrap_or(0);
            // `->limit(30)`: 30 characters, then an ellipsis
            let location = setting.location.clone().map(|location| {
                if location.chars().count() > 30 {
                    format!("{}...", location.chars().take(30).collect::<String>())
                } else {
                    location
                }
            });
            Row::new(setting.id.to_string())
                .cell("name", setting.name.clone())
                .cell("type", setting.kind.clone())
                .cell("location", json!(location))
                .cell("enabled", setting.enabled.unwrap_or(true))
                .cell("series_count", count(&series))
                .cell("channels_count", count(&channels))
                .cell("groups_count", count(&groups))
                .cell("categories_count", count(&categories))
                .actions(&actions)
        })
        .collect();

    let users: Vec<Choice> = User::query()
        .filter(User::id.ne(user.id))
        .order_by(col("name").asc())
        .get()
        .await?
        .into_iter()
        .map(|other| Choice::new(&other.id.to_string(), &other.name))
        .collect();
    let mut row_actions = vec![
        Action::delete("delete", "Delete", "/stream-file-settings/{key}")
            .icon_only()
            .confirm(
                "Delete Stream File Setting",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        Action::visit("edit", "Edit", "/stream-file-settings/{key}/edit")
            .icon(Icon::Pencil)
            .icon_only(),
    ];
    if user.is_admin {
        row_actions.push(
            Action::post("copy", "Copy to User", "/stream-file-settings/{key}/copy")
                .icon(Icon::UserPlus)
                .icon_only()
                .confirm(
                    "Copy to Users",
                    Some("Select one or more users to copy this record to."),
                    "Copy",
                )
                .field(Field::multi_select("user_ids", "Users", users))
                .rules_from::<CopyTargets>(),
        );
    }

    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("name", "Name").sortable(),
            Column::badge("type", "Type")
                .sortable()
                .colors(&[("series", Tone::Info), ("vod", Tone::Success)]),
            Column::text("location", "Location").toggleable(),
            Column::toggle("enabled", "Enabled", "/stream-file-settings/{key}/flags"),
            Column::text("series_count", "Series").toggleable(),
            Column::text("channels_count", "VOD").toggleable(),
            Column::text("groups_count", "Groups").toggleable(),
            Column::text("categories_count", "Categories").toggleable(),
        ],
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::visit("create", "New Setting", "/stream-file-settings/create")
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions,
        bulk_actions: vec![
            Action::delete("delete", "Delete selected", "/stream-file-settings").confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        record_action: Some("edit".to_owned()),
        poll: None,
        select_all: None,
        filters,
        empty: "No stream file settings".to_owned(),
    };
    Ok(Index { table }.render())
}

#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enabled: Option<bool>,
}

/// The Enabled switch.
pub async fn flags(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let setting = find(&user, id).await?;
    if let Some(enabled) = input.enabled {
        StreamFileSetting::query()
            .filter(StreamFileSetting::id.eq(setting.id))
            .update_values(Values::new().set("enabled", enabled).set("updated_at", now().await?))
            .await?;
    }
    Ok(Redirect::back())
}

pub async fn destroy(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    access(&user)?;
    find(&user, id).await?.delete().await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    for setting in owned(&user).filter(StreamFileSetting::id.is_in(ids)).get().await? {
        setting.delete().await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct CopyTargets {
    #[validate(required, label = "Users")]
    user_ids: Vec<String>,
}

/// `CopyToUserAction`: a copy of the setting for each picked user (admins only).
pub async fn copy_to_users(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<CopyTargets>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    laravel::abort_if(!user.is_admin, 403)?;
    let setting = find(&user, id).await?;
    let now = now().await?;
    let mut copied = 0;
    for target in input.user_ids.iter().filter_map(|id| id.parse::<i64>().ok()) {
        if User::query().find(target).await?.is_none() {
            continue;
        }
        db::table("stream_file_settings")
            .insert(
                replica(&setting)
                    .set("user_id", target)
                    .set("created_at", now)
                    .set("updated_at", now),
            )
            .await?;
        copied += 1;
    }
    let body = if copied == 1 {
        lang::get!("Copied to 1 user.")
    } else {
        lang::get!("Copied to :count users.", count = copied.to_string())
    };
    toast("success", "Copied successfully", Some(&body))?;
    Ok(Redirect::back())
}

/// `$record->replicate()`: every column but the key, owner and timestamps.
fn replica(setting: &StreamFileSetting) -> Values {
    let mut values = Values::new()
        .set("name", setting.name.clone())
        .set("description", setting.description.clone())
        .set("type", setting.kind.clone())
        .set("location", setting.location.clone())
        .set("path_structure", setting.path_structure.clone())
        .set("filename_metadata", setting.filename_metadata.clone())
        .set("folder_metadata", setting.folder_metadata.clone())
        .set("name_filter_patterns", setting.name_filter_patterns.clone())
        .set("media_server_integration_id", setting.media_server_integration_id)
        .set("movie_format", setting.movie_format.clone())
        .set("episode_format", setting.episode_format.clone())
        .set("version_detection_pattern", setting.version_detection_pattern.clone())
        .set("trash_movie_components", setting.trash_movie_components.clone())
        .set("trash_episode_components", setting.trash_episode_components.clone());
    // The columns with defaults, set only when the row has a value
    for (column, value) in [
        ("enabled", setting.enabled),
        ("clean_special_chars", setting.clean_special_chars),
        ("remove_consecutive_chars", setting.remove_consecutive_chars),
        ("name_filter_enabled", setting.name_filter_enabled),
        ("generate_nfo", setting.generate_nfo),
        ("refresh_media_server", setting.refresh_media_server),
        ("group_versions", setting.group_versions),
        ("use_stream_stats", setting.use_stream_stats),
        ("trash_guide_naming_enabled", setting.trash_guide_naming_enabled),
    ] {
        if let Some(value) = value {
            values = values.set(column, value);
        }
    }
    for (column, value) in [
        ("url_type", &setting.url_type),
        ("tmdb_id_format", &setting.tmdb_id_format),
        ("tmdb_id_apply_to", &setting.tmdb_id_apply_to),
        ("replace_char", &setting.replace_char),
    ] {
        if let Some(value) = value {
            values = values.set(column, value.clone());
        }
    }
    if let Some(delay) = setting.refresh_delay_seconds {
        values = values.set("refresh_delay_seconds", delay);
    }
    values
}
