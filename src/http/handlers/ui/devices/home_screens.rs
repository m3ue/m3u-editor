//! Home Screens (`TvHomeScreenResource`, gated as Settings Profiles are): one playlist's M3U TV
//! Home screen, the order of the app's sections, their nav and Home toggles, and extra rows
//! inside them (a category, or a sports league's games). Saved normalized
//! (`crate::xtream::client_config::layout`), and the playlist's signed-in devices are told to
//! refetch their client config.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::validation::InvalidInput;
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use super::profiles::access;
use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Form, FormSection, FormTab, Icon, Method, Row, Table, Tone, Variant, toast,
};
use crate::models::User;
use crate::playlist::output::Kind;
use crate::sports::Sports;
use crate::support::json as php_json;
use crate::support::lang;
use crate::support::settings::GeneralSettings;
use crate::xtream::client_config::{SECTIONS, home_screen_categories, layout};

pub(super) fn routes(route: &mut Router) {
    route.get("/devices/home-screens", index);
    route.post("/devices/home-screens", store);
    route.delete("/devices/home-screens", destroy_selected);
    route.get("/devices/home-screens/create", create);
    route.get("/devices/home-screens/{record}/edit", edit);
    route.put("/devices/home-screens/{record}", update);
    route.delete("/devices/home-screens/{record}", destroy);
    route.post("/devices/home-screens/{record}/duplicate", duplicate);
}

/// `TvHomeScreenLayout::MIN_APP_VERSION`.
const MIN_APP_VERSION: &str = "1.3.0";

/// `TvHomeScreenLayout::SPORTS_DEFAULT_LIMIT` and `SPORTS_MAX_LIMIT`.
const SPORTS_DEFAULT_LIMIT: i64 = 12;
const SPORTS_MAX_LIMIT: i64 = 30;

/// `TvHomeScreen::TARGET_COLUMNS`, with each type's labels (`playlistTypeLabels()`).
const TARGETS: &[(&str, Kind, &str, &str)] = &[
    ("playlist_id", Kind::Standard, "Playlists", "Playlist"),
    (
        "custom_playlist_id",
        Kind::Custom,
        "Custom Playlists",
        "Custom Playlist",
    ),
    (
        "merged_playlist_id",
        Kind::Merged,
        "Merged Playlists",
        "Merged Playlist",
    ),
    ("playlist_alias_id", Kind::Alias, "Playlist Aliases", "Playlist Alias"),
];

/// `TvHomeScreenLayout::sectionLabels()`.
fn section_label(key: &str) -> &'static str {
    match key {
        "live_tv" => "Live TV",
        "sports" => "Sports",
        "movies" => "Movies",
        "series" => "Series",
        "aiostreams" => "AIOStreams",
        "dvr" => "DVR",
        _ => "Requests",
    }
}

/// `TvHomeScreenLayout::categoryTypeFor()`.
fn category_type(section: &str) -> Option<&'static str> {
    match section {
        "live_tv" => Some("live"),
        "movies" => Some("vod"),
        "series" => Some("series"),
        _ => None,
    }
}

/// `TvHomeScreenLayout::customKindFor()`.
fn custom_kind(section: &str) -> Option<&'static str> {
    SECTIONS
        .iter()
        .find(|(key, ..)| *key == section)
        .and_then(|(_, kind, _)| *kind)
}

/// `modeOptions()`.
fn modes() -> Vec<(String, String)> {
    vec![
        ("default".to_owned(), "Default (user can change)".to_owned()),
        ("enforced".to_owned(), "Enforced (locked)".to_owned()),
    ]
}

/// A mode's label (an unknown mode reads as `default`).
fn mode_label(mode: Option<&str>) -> String {
    lang::get(if mode == Some("enforced") {
        "Enforced (locked)"
    } else {
        "Default (user can change)"
    })
}

#[laravel::model::model(table = "tv_home_screens")]
struct HomeScreen {
    id: i64,
    user_id: i64,
    playlist_id: Option<i64>,
    custom_playlist_id: Option<i64>,
    merged_playlist_id: Option<i64>,
    playlist_alias_id: Option<i64>,
    name: Option<String>,
    description: Option<String>,
    mode: Option<String>,
    sections: Option<Value>,
}

impl HomeScreen {
    /// The playlist it belongs to, as its column and id.
    fn target(&self) -> Option<(&'static str, Kind, i64)> {
        [
            self.playlist_id,
            self.custom_playlist_id,
            self.merged_playlist_id,
            self.playlist_alias_id,
        ]
        .into_iter()
        .zip(TARGETS)
        .find_map(|(id, (column, kind, ..))| id.filter(|id| *id != 0).map(|id| (*column, *kind, id)))
    }

    /// `target_key`: `<column>:<id>`.
    fn target_key(&self) -> Option<String> {
        self.target().map(|(column, _, id)| format!("{column}:{id}"))
    }

    /// `customRowCount()`.
    fn custom_row_count(&self) -> usize {
        layout(self.sections.as_ref())
            .iter()
            .map(|section| {
                section["rows"]
                    .as_array()
                    .map_or(0, |rows| rows.iter().filter(|row| row["kind"] != "default").count())
            })
            .sum()
    }
}

/// `HasUserFiltering`: the user's own Home screens.
fn owned(user: &User) -> db::Builder<HomeScreen> {
    HomeScreen::query().filter(HomeScreen::user_id.eq(user.id))
}

async fn find(user: &User, id: i64) -> laravel::Result<HomeScreen> {
    access(user).await?;
    owned(user).find(id).await?.or_abort(404)
}

/// `TvHomeScreen::resolveTargetKey()`: the column, kind and id a `<column>:<id>` key names,
/// when the user owns that playlist.
async fn resolve_target(key: Option<&str>, user: &User) -> laravel::Result<Option<(&'static str, Kind, i64)>> {
    let Some((column, id)) = key.and_then(|key| key.split_once(':')) else {
        return Ok(None);
    };
    let Some((column, kind, ..)) = TARGETS.iter().find(|(name, ..)| *name == column) else {
        return Ok(None);
    };
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(None);
    }
    let Ok(id) = id.parse::<i64>() else {
        return Ok(None);
    };
    let owned = db::table(kind.table())
        .filter(col("id").eq(id) & col("user_id").eq(user.id))
        .exists()
        .await?;
    Ok(owned.then_some((*column, *kind, id)))
}

/// `availablePlaylistOptions()`: the user's playlists of every type that don't have a Home
/// screen yet, plus `except`'s own, keyed `<column>:<id>` and labeled with their type.
async fn available_playlists(user: &User, except: Option<i64>) -> laravel::Result<Vec<(String, String)>> {
    let mut options = Vec::new();
    for (column, kind, _, label) in TARGETS {
        let mut taken = db::table("tv_home_screens").filter(col(*column).is_not_null());
        if let Some(id) = except {
            taken = taken.filter(col("id").ne(id));
        }
        let taken: Vec<i64> = taken.pluck(*column).await?;
        let mut playlists = db::table(kind.table()).filter(col("user_id").eq(user.id));
        if !taken.is_empty() {
            playlists = playlists.filter(col("id").is_not_in(taken));
        }
        let playlists: Vec<(i64, Option<String>)> = playlists.select(["id", "name"]).order_by("name").get().await?;
        let type_label = lang::get(label);
        for (id, name) in playlists {
            options.push((
                format!("{column}:{id}"),
                format!("{} ({type_label})", name.unwrap_or_default()),
            ));
        }
    }
    Ok(options)
}

/// The list.
#[derive(Page)]
#[page("devices/HomeScreens")]
pub struct HomeScreens {
    table: Table,
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<resource::TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user).await?;
    let (screens, sort, pagination) = resource::paginate(owned(&user), &query, &["name"], &["name"], "id").await?;
    let mut rows = Vec::new();
    for screen in &screens {
        let mut row = Row::new(screen.id.to_string())
            .cell("name", json!(screen.name))
            .cell("mode", mode_label(screen.mode.as_deref()))
            .cell("custom_rows", screen.custom_row_count())
            .actions(&["delete", "edit", "duplicate"]);
        if let Some((_, kind, id)) = screen.target() {
            let name: Option<String> = db::table(kind.table()).filter(col("id").eq(id)).value("name").await?;
            let type_label = TARGETS
                .iter()
                .find(|(_, target, ..)| *target == kind)
                .map_or("", |(.., label)| label);
            row = row
                .cell("target", json!(name))
                .description("target", lang::get(type_label));
        }
        rows.push(row);
    }
    let duplicate_options = available_playlists(&user, None).await?;
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("name", "Name").sortable(),
            Column::text("target", "Playlist"),
            Column::badge("mode", "Layout")
                .colors(&[(&mode_label(Some("enforced")), Tone::Warning), ("*", Tone::Gray)]),
            Column::badge("custom_rows", "Custom Rows"),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::visit("create", "New Home Screen", "/devices/home-screens/create")
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![
            Action::delete("delete", "Delete", "/devices/home-screens/{key}")
                .icon_only()
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
            Action::visit("edit", "Edit", "/devices/home-screens/{key}/edit")
                .icon(Icon::Pencil)
                .icon_only(),
            Action::post(
                "duplicate",
                "Duplicate to another playlist",
                "/devices/home-screens/{key}/duplicate",
            )
            .icon(Icon::Copy)
            .icon_only()
            .confirm("Duplicate to another playlist", None, "Duplicate")
            .field(Field::select("target_key", "Playlist", duplicate_options).required()),
        ],
        bulk_actions: vec![
            Action::delete("delete", "Delete selected", "/devices/home-screens").confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        record_action: Some("edit".to_owned()),
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: "No home screens".to_owned(),
    };
    Ok(HomeScreens { table }.render())
}

/// The create and edit page.
#[derive(Page)]
#[page("devices/HomeScreenForm")]
pub struct HomeScreenForm {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

/// The playlist's categories by section (`TvHomeScreenCategories::for()`), for an edit page.
type SectionCategories = BTreeMap<&'static str, Vec<Choice>>;

async fn section_categories(kind: Kind, id: i64, root_url: &str) -> laravel::Result<SectionCategories> {
    let mut categories = BTreeMap::new();
    let Some(playlist) = crate::playlist::output::find(kind, id).await? else {
        return Ok(categories);
    };
    for section in ["live_tv", "movies", "series"] {
        let category_type = category_type(section).unwrap_or_default();
        let options = home_screen_categories(playlist.clone(), category_type, root_url.to_owned()).await?;
        categories.insert(
            section,
            options.iter().map(|(id, name)| Choice::new(id, name)).collect(),
        );
    }
    Ok(categories)
}

/// `leagueOptions()`, each labeled with its sport.
fn league_options(sports: &Sports) -> Vec<Choice> {
    sports
        .leagues()
        .iter()
        .map(|league| {
            let id = php_json::to_string(&league["id"]);
            let name = php_json::to_string(&league["name"]);
            let sport = php_json::to_string(&league["sport_name"]);
            let label = if sport.is_empty() {
                name
            } else {
                format!("{name} ({sport})")
            };
            Choice::new(&id, &label)
        })
        .collect()
}

fn rows_repeater(categories: Option<&SectionCategories>, sports: &Sports) -> Field {
    let category_sections = json!(["live_tv", "movies", "series"]);
    let mut category = Field::select("category_id", "Category", Vec::<(String, String)>::new())
        .help("Categories and Dynamic Groups from the playlist above.")
        .required()
        .visible_when_equals("section", category_sections)
        .hidden_when_all(&[("kind", json!("default"))]);
    if let Some(categories) = categories {
        for (section, options) in categories {
            category = category.options_when("section", *section, options.clone());
        }
    }
    let sports_only = |field: Field| {
        field
            .visible_when_equals("section", json!(["sports"]))
            .hidden_when_all(&[("kind", json!("default"))])
    };
    let custom_only = |field: Field| field.hidden_when_all(&[("kind", json!("default"))]);
    let mut defaults = BTreeMap::new();
    defaults.insert("kind".to_owned(), json!("custom"));
    defaults.insert("range".to_owned(), json!("today"));
    defaults.insert("limit".to_owned(), json!(SPORTS_DEFAULT_LIMIT));
    Field::repeater(
        "rows",
        "Rows",
        vec![
            Field::hidden("id", Value::Null),
            Field::hidden("kind", json!("custom")),
            custom_only(Field::text("title", "Title").required()).column_span_full(),
            category.column_span_full(),
            sports_only(Field::multi_select("leagues", "Leagues", league_options(sports)).required())
                .column_span_full(),
            sports_only(
                Field::select(
                    "range",
                    "Games from",
                    [
                        ("today".to_owned(), "Today".to_owned()),
                        ("next_3_days".to_owned(), "The next 3 days".to_owned()),
                    ],
                )
                .required(),
            ),
            sports_only(Field::number("limit", "Games to show", Some(1), Some(SPORTS_MAX_LIMIT)).required()),
            custom_only(Field::date("window_from", "Show from"))
                .help("Optional. Only the month and day count, so it repeats every year."),
            custom_only(Field::date("window_to", "Show until")),
        ],
        2,
    )
    .repeater_items("Add row", &["title"], "New row", defaults)
    .reorderable()
    .addable_when("can_add", json!(true))
    .kept_when("kind", json!("default"))
    .column_span_full()
}

fn form(
    url: String,
    method: Method,
    values: BTreeMap<String, Value>,
    submit: &str,
    playlists: Vec<(String, String)>,
    categories: Option<&SectionCategories>,
    sports: &Sports,
) -> Form {
    let editing = method == Method::Put;
    let mut target = Field::select("target_key", "Playlist", playlists)
        .help(if editing {
            "Every login to this playlist gets this Home screen. To use this layout for another playlist, duplicate it."
        } else {
            "Every login to this playlist gets this Home screen, including the Playlist Auths assigned to it. Each playlist can have one."
        })
        .required()
        .column_span_full();
    if editing {
        // Category rows belong to the playlist, so it's only picked on create
        target = target.disabled(true);
    }
    let mut layout_fields = Vec::new();
    if !editing {
        layout_fields.push(
            Field::callout(
                "categories_after_save",
                None,
                lang::get("Category rows can be added once the Home screen is saved, from the playlist's categories."),
                Tone::Info,
            )
            .column_span_full(),
        );
    }
    layout_fields.push(
        // One line per section, its switches beside its name, opened to manage its rows
        Field::repeater(
            "sections",
            "",
            vec![
                Field::hidden("section", Value::Null),
                Field::hidden("label", Value::Null),
                Field::hidden("can_add", json!(false)),
                Field::toggle("nav", "Show in nav").on(),
                Field::toggle("home", "Show on Home").on(),
                rows_repeater(categories, sports),
            ],
            1,
        )
        .repeater_items("Add", &["label"], "Section", BTreeMap::new())
        .header_fields(&["nav", "home"])
        .collapsed()
        .fixed()
        .reorderable()
        .column_span_full(),
    );
    Form {
        url,
        method,
        tabs: vec![FormTab {
            name: "home-screen".to_owned(),
            label: "Home Screen".to_owned(),
            icon: None,
            sections: vec![
                FormSection::new(
                    None,
                    vec![
                        Field::callout(
                            "requires",
                            Some(&lang::trans("Requires M3U TV :version or later", &[("version", &MIN_APP_VERSION)])),
                            lang::get("Older versions ignore Home Screens and keep their own layout."),
                            Tone::Info,
                        )
                        .column_span_full(),
                        target,
                        Field::text("name", "Name").required().column_span_full(),
                        Field::textarea("description", "Description").column_span_full(),
                        Field::select("mode", "Layout", modes())
                            .help("Default: the user can still rearrange Navigation & Home in the app. Enforced: the layout is locked.")
                            .required()
                            .column_span_full(),
                    ],
                ),
                FormSection::new(Some("Sections"), layout_fields)
                    .description("Drag to reorder. Home, Search, Continue Watching, Notifications and Settings always stay where they are in the app."),
            ],
        }],
        values,
        submit_label: submit.to_owned(),
    }
}

/// A saved month and day (`MM-DD`) as the date picker holds it (a leap year, so February 29
/// can be picked).
fn picker_date(month_day: &Value) -> Value {
    month_day
        .as_str()
        .map_or(Value::Null, |month_day| json!(format!("2000-{month_day}")))
}

/// The layout as the form's section cards, each row as a card of flat fields.
fn section_cards(sections: Option<&Value>, sports_enabled: bool, categories_ready: bool) -> Vec<Value> {
    layout(sections)
        .into_iter()
        .map(|section| {
            let key = section["section"].as_str().unwrap_or_default().to_owned();
            let can_add = match custom_kind(&key) {
                Some("category") => categories_ready,
                Some("sports_fixtures") => sports_enabled,
                _ => false,
            };
            let rows: Vec<Value> = section["rows"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|row| {
                    if row["kind"] == "default" {
                        return json!({
                            "id": "default",
                            "kind": "default",
                            "title": lang::get("Built-in row"),
                        });
                    }
                    let params = &row["params"];
                    json!({
                        "id": row["id"],
                        "kind": row["kind"],
                        "title": row["title"],
                        "category_id": params.get("category_id").cloned().unwrap_or(Value::Null),
                        "leagues": params.get("leagues").cloned().unwrap_or(json!([])),
                        "range": params.get("range").cloned().unwrap_or(json!("today")),
                        "limit": params.get("limit").cloned().unwrap_or(json!(SPORTS_DEFAULT_LIMIT)),
                        "window_from": picker_date(&row["window"]["from"]),
                        "window_to": picker_date(&row["window"]["to"]),
                    })
                })
                .collect();
            json!({
                "section": key,
                "label": lang::get(section_label(&key)),
                "can_add": can_add,
                "nav": section["nav"],
                "home": section["home"],
                "rows": rows,
            })
        })
        .collect()
}

fn values(screen: Option<&HomeScreen>, sports_enabled: bool) -> BTreeMap<String, Value> {
    let mut values = BTreeMap::new();
    values.insert("target_key".to_owned(), json!(screen.and_then(HomeScreen::target_key)));
    values.insert("name".to_owned(), json!(screen.and_then(|screen| screen.name.clone())));
    values.insert(
        "description".to_owned(),
        json!(screen.and_then(|screen| screen.description.clone())),
    );
    values.insert(
        "mode".to_owned(),
        json!(
            screen
                .and_then(|screen| screen.mode.clone())
                .unwrap_or_else(|| "default".to_owned())
        ),
    );
    values.insert(
        "sections".to_owned(),
        Value::Array(section_cards(
            screen.and_then(|screen| screen.sections.as_ref()),
            sports_enabled,
            screen.is_some(),
        )),
    );
    values
}

fn sports(settings: &GeneralSettings) -> Sports {
    Sports::new(settings, crate::support::app_time::instant(), settings.timezone())
}

pub async fn create(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    access(&user).await?;
    let settings = GeneralSettings::load().await?;
    let sports = sports(&settings);
    Ok(HomeScreenForm {
        title: lang::get("New Home Screen"),
        actions: Vec::new(),
        form: form(
            "/devices/home-screens".to_owned(),
            Method::Post,
            values(None, sports.is_enabled()),
            "Create",
            available_playlists(&user, None).await?,
            None,
            &sports,
        ),
    }
    .render())
}

pub async fn edit(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let screen = find(&user, id).await?;
    let settings = GeneralSettings::load().await?;
    let sports = sports(&settings);
    let categories = match screen.target() {
        Some((_, kind, target)) => {
            Some(section_categories(kind, target, &crate::http::base_url::root_url(&request)).await?)
        }
        None => None,
    };
    Ok(HomeScreenForm {
        title: screen.name.clone().unwrap_or_default(),
        actions: vec![
            Action::delete("delete", "Delete", format!("/devices/home-screens/{id}?to=index")).confirm(
                "Delete",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        form: form(
            format!("/devices/home-screens/{id}"),
            Method::Put,
            values(Some(&screen), sports.is_enabled()),
            "Save changes",
            available_playlists(&user, Some(screen.id)).await?,
            categories.as_ref(),
            &sports,
        ),
    }
    .render())
}

#[laravel::input]
#[validate(anyone)]
pub struct HomeScreenInput {
    target_key: Option<String>,
    #[validate(required, max_length(255))]
    name: String,
    #[validate(max_length(255))]
    description: Option<String>,
    mode: Option<String>,
    #[serde(default)]
    sections: Vec<Value>,
}

fn message(rule: &str, attribute: &str) -> String {
    lang::trans(rule, &[("attribute", &lang::get(attribute))])
}

/// The section cards as the `sections` column holds them, checked as the form's rules check
/// them (a custom row's title, category or leagues, games to show, and both ends of a window).
fn posted_sections(cards: &[Value]) -> Result<Value, InvalidInput> {
    let mut errors = InvalidInput::new();
    let mut sections = Vec::new();
    for (index, card) in cards.iter().enumerate() {
        let Some(key) = card.get("section").and_then(Value::as_str) else {
            continue;
        };
        let mut rows = Vec::new();
        for (at, row) in card
            .get("rows")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let path = |field: &str| format!("sections.{index}.rows.{at}.{field}");
            if row.get("kind").and_then(Value::as_str) == Some("default") {
                rows.push(json!({ "kind": "default" }));
                continue;
            }
            let Some(kind) = custom_kind(key) else {
                continue;
            };
            let filled = |field: &str| row.get(field).is_some_and(php_json::filled);
            if !filled("title") {
                errors.add(path("title"), message("The :attribute field is required.", "Title"));
            } else if php_json::to_string(&row["title"]).chars().count() > 100 {
                errors.add(
                    path("title"),
                    lang::trans(
                        "The :attribute field must not be greater than :max characters.",
                        &[("attribute", &lang::get("Title")), ("max", &"100")],
                    ),
                );
            }
            let params = if kind == "category" {
                if !filled("category_id") {
                    errors.add(
                        path("category_id"),
                        message("The :attribute field is required.", "Category"),
                    );
                }
                json!({ "category_id": row.get("category_id").cloned().unwrap_or(Value::Null) })
            } else {
                let leagues = row.get("leagues").and_then(Value::as_array);
                if leagues.is_none_or(Vec::is_empty) {
                    errors.add(path("leagues"), message("The :attribute field is required.", "Leagues"));
                }
                let limit = row.get("limit").filter(|limit| php_json::filled(limit));
                match limit {
                    None => {
                        errors.add(
                            path("limit"),
                            message("The :attribute field is required.", "Games to show"),
                        );
                    }
                    Some(limit) if !php_json::is_numeric(limit) => {
                        errors.add(
                            path("limit"),
                            message("The :attribute field must be a number.", "Games to show"),
                        );
                    }
                    Some(limit) if php_json::float(limit) < 1.0 => {
                        errors.add(
                            path("limit"),
                            lang::trans(
                                "The :attribute field must be at least :min.",
                                &[("attribute", &lang::get("Games to show")), ("min", &"1")],
                            ),
                        );
                    }
                    Some(limit) if php_json::float(limit) > SPORTS_MAX_LIMIT as f64 => {
                        errors.add(
                            path("limit"),
                            lang::trans(
                                "The :attribute field must not be greater than :max.",
                                &[
                                    ("attribute", &lang::get("Games to show")),
                                    ("max", &SPORTS_MAX_LIMIT.to_string()),
                                ],
                            ),
                        );
                    }
                    Some(_) => {}
                }
                json!({
                    "leagues": row.get("leagues").cloned().unwrap_or(json!([])),
                    "range": row.get("range").cloned().unwrap_or(json!("today")),
                    "limit": row.get("limit").cloned().unwrap_or(Value::Null),
                })
            };
            // Each end is required while the other is picked
            match (filled("window_from"), filled("window_to")) {
                (true, false) => {
                    errors.add(
                        path("window_to"),
                        message("The :attribute field is required.", "Show until"),
                    );
                }
                (false, true) => {
                    errors.add(
                        path("window_from"),
                        message("The :attribute field is required.", "Show from"),
                    );
                }
                _ => {}
            }
            let mut saved = json!({
                "id": row.get("id").cloned().unwrap_or(Value::Null),
                "kind": kind,
                "title": row.get("title").cloned().unwrap_or(Value::Null),
                "params": params,
            });
            if filled("window_from") && filled("window_to") {
                saved["window"] = json!({ "from": row["window_from"], "to": row["window_to"] });
            }
            rows.push(saved);
        }
        sections.push(json!({
            "section": key,
            "nav": card.get("nav").cloned().unwrap_or(json!(true)),
            "home": card.get("home").cloned().unwrap_or(Value::Null),
            "rows": rows,
        }));
    }
    if errors.is_empty() {
        Ok(Value::Array(layout(Some(&Value::Array(sections)))))
    } else {
        Err(errors)
    }
}

/// `saving`: an unknown mode saves as `default`.
fn mode(input: &HomeScreenInput) -> &str {
    match input.mode.as_deref() {
        Some("enforced") => "enforced",
        _ => "default",
    }
}

pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<HomeScreenInput>,
) -> laravel::Result<Redirect> {
    access(&user).await?;
    let available = available_playlists(&user, None).await?;
    let target = match input.target_key.as_deref() {
        Some(key) if available.iter().any(|(option, _)| option == key) => resolve_target(Some(key), &user).await?,
        _ => None,
    };
    let Some((column, kind, target_id)) = target else {
        let mut errors = InvalidInput::new();
        errors.add(
            "target_key",
            if input.target_key.as_deref().is_none_or(str::is_empty) {
                message("The :attribute field is required.", "Playlist")
            } else {
                message("The selected :attribute is invalid.", "Playlist")
            },
        );
        return Err(errors.into());
    };
    let sections = posted_sections(&input.sections)?;
    let now = fresh_timestamp().await?;
    let id: i64 = db::table("tv_home_screens")
        .insert_get_id(
            Values::new()
                .set("user_id", user.id)
                .set(column, target_id)
                .set("name", input.name.trim().to_owned())
                .set("description", input.description.clone())
                .set("mode", mode(&input))
                .set("sections", db::Json(sections))
                .set("created_at", now)
                .set("updated_at", now),
            "id",
        )
        .await?;
    crate::tv_notifications::notify_playlists(&[(kind, target_id)]).await?;
    toast("success", "Created", None)?;
    Ok(Redirect::to(format!("/devices/home-screens/{id}/edit")))
}

pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<HomeScreenInput>,
) -> laravel::Result<Redirect> {
    let screen = find(&user, id).await?;
    let sections = posted_sections(&input.sections)?;
    db::table("tv_home_screens")
        .filter(col("id").eq(screen.id))
        .update(
            Values::new()
                .set("name", input.name.trim().to_owned())
                .set("description", input.description.clone())
                .set("mode", mode(&input))
                .set("sections", db::Json(sections))
                .set("updated_at", fresh_timestamp().await?),
        )
        .await?;
    if let Some((_, kind, target)) = screen.target() {
        crate::tv_notifications::notify_playlists(&[(kind, target)]).await?;
    }
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

async fn delete(screen: HomeScreen) -> laravel::Result<()> {
    db::table("tv_home_screens")
        .filter(col("id").eq(screen.id))
        .delete()
        .await?;
    if let Some((_, kind, target)) = screen.target() {
        crate::tv_notifications::notify_playlists(&[(kind, target)]).await?;
    }
    Ok(())
}

pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<resource::list::AfterDelete>,
) -> laravel::Result<Redirect> {
    let screen = find(&user, id).await?;
    delete(screen).await?;
    toast("success", "Deleted", None)?;
    Ok(if after.to.as_deref() == Some("index") {
        Redirect::to("/devices/home-screens")
    } else {
        Redirect::back()
    })
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user).await?;
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    for screen in owned(&user).filter(HomeScreen::id.is_in(ids)).get().await? {
        delete(screen).await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct DuplicateInput {
    target_key: Option<String>,
}

/// `duplicateAction()`: copies a Home screen to another playlist, leaving out the category
/// rows whose categories that playlist doesn't have (category ids belong to a playlist).
pub async fn duplicate(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    submitted: laravel::validation::ValidRequest<DuplicateInput>,
) -> laravel::Result<Redirect> {
    let screen = find(&user, id).await?;
    let root_url = crate::http::base_url::root_url(submitted.request());
    let (input, _) = submitted.into_parts();
    let available = available_playlists(&user, None).await?;
    let target = match input.target_key.as_deref() {
        Some(key) if available.iter().any(|(option, _)| option == key) => resolve_target(Some(key), &user).await?,
        _ => None,
    };
    let Some((column, kind, target_id)) = target else {
        let mut errors = InvalidInput::new();
        errors.add("target_key", message("The :attribute field is required.", "Playlist"));
        return Err(errors.into());
    };
    let categories = section_categories(kind, target_id, &root_url).await?;
    let mut dropped = 0;
    let sections: Vec<Value> = layout(screen.sections.as_ref())
        .into_iter()
        .map(|mut section| {
            let key = section["section"].as_str().unwrap_or_default().to_owned();
            let offered = categories.get(key.as_str());
            if let Some(rows) = section["rows"].as_array_mut() {
                let before = rows.len();
                rows.retain(|row| {
                    row["kind"] != "category"
                        || offered.is_some_and(|options| {
                            let id = php_json::to_string(&row["params"]["category_id"]);
                            options.iter().any(|choice| choice.value == id)
                        })
                });
                dropped += before - rows.len();
            }
            section
        })
        .collect();
    let now = fresh_timestamp().await?;
    db::table("tv_home_screens")
        .insert(
            Values::new()
                .set("user_id", screen.user_id)
                .set(column, target_id)
                .set("name", screen.name.clone())
                .set("description", screen.description.clone())
                .set("mode", screen.mode.clone().unwrap_or_else(|| "default".to_owned()))
                .set("sections", db::Json(Value::Array(sections)))
                .set("created_at", now)
                .set("updated_at", now),
        )
        .await?;
    crate::tv_notifications::notify_playlists(&[(kind, target_id)]).await?;
    let playlist: Option<String> = db::table(kind.table())
        .filter(col("id").eq(target_id))
        .value("name")
        .await?;
    let body = (dropped > 0).then(|| {
        lang::trans(
            ":count category rows were left out, since :playlist doesn't have those categories.",
            &[
                ("count", &dropped.to_string()),
                ("playlist", &playlist.as_deref().unwrap_or_default()),
            ],
        )
    });
    toast("success", "Home screen duplicated", body.as_deref())?;
    Ok(Redirect::back())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_month_and_day_reads_as_a_leap_year_date() {
        assert_eq!(picker_date(&json!("02-29")), json!("2000-02-29"));
        assert_eq!(picker_date(&Value::Null), Value::Null);
    }
}
