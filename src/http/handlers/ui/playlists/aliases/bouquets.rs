//! Bouquets (`BouquetResource`): reusable selections of a playlist's groups and categories
//! that playlist aliases allow or block. The list, with Clean up missing and deletes, and the
//! create and edit pages, whose group pickers (the alias Channel Filter's, over the bouquet's
//! target) show once the bouquet is saved.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::validation::{InvalidInput, Sometimes};
use laravel_rust_wayfinder::Page;
use serde_json::{Map, Value, json};

use super::super::sources::processing::ValidRegexPattern;
use super::filter::{self, Kind, Source};
use crate::http::handlers::ui::resource::list::{AfterDelete, Selected, fresh_timestamp};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Form, FormSection, FormTab, Icon, Method, RegexTester, Row, Table, TableQuery,
    TableSelectColumn, TableSelectPage, TableSelectQuery, Tone, Variant, toast,
};
use crate::models::{Bouquet, User};
use crate::playlist::bouquets::{clear_alias_epg_caches, remove_stale, stale_names};
use crate::support::settings::GeneralSettings;
use crate::support::{lang, php_date_format};

const PATH: &str = "/aliases/bouquets";
const TABLE: &str = "bouquets";

/// The page's routes.
pub(super) fn routes(route: &mut Router) {
    route.get(PATH, index);
    route.delete(PATH, destroy_selected);
    route.get("/aliases/bouquets/create", create);
    route.post(PATH, store);
    route.get("/aliases/bouquets/{record}/edit", edit);
    route.put("/aliases/bouquets/{record}", update);
    route.delete("/aliases/bouquets/{record}", destroy);
    route.post("/aliases/bouquets/{record}/clean-up", clean_up);
    route.post("/aliases/bouquets/{record}/picker/{kind}", picker_rows);
}

/// A `bouquets` row: the columns the pages read and save.
#[derive(db::FromRow, Clone, Debug)]
struct BouquetRow {
    id: i64,
    user_id: i64,
    playlist_id: Option<i64>,
    custom_playlist_id: Option<i64>,
    merged_playlist_id: Option<i64>,
    name: String,
    description: Option<String>,
    kind: String,
    group_selections: Option<Value>,
    auto_include_new_live: bool,
    auto_include_new_vod: bool,
    auto_include_live_patterns: Option<Value>,
    auto_include_vod_patterns: Option<Value>,
    updated_at: Option<Timestamp>,
}

impl BouquetRow {
    /// `targetType()`.
    fn target_type(&self) -> &'static str {
        if self.custom_playlist_id.is_some() {
            "custom_playlist"
        } else if self.merged_playlist_id.is_some() {
            "merged_playlist"
        } else {
            "playlist"
        }
    }

    fn target_id(&self) -> Option<i64> {
        self.custom_playlist_id.or(self.merged_playlist_id).or(self.playlist_id)
    }

    async fn source(&self) -> laravel::Result<Option<Source>> {
        Source::of_target(
            self.user_id,
            self.playlist_id,
            self.custom_playlist_id,
            self.merged_playlist_id,
        )
        .await
    }

    fn selections(&self) -> Map<String, Value> {
        match &self.group_selections {
            Some(Value::Object(map)) => map.clone(),
            _ => Map::new(),
        }
    }

    fn is_block(&self) -> bool {
        self.kind == "block"
    }
}

/// The user's bouquet, else a 404.
async fn find(user: &User, id: i64) -> laravel::Result<BouquetRow> {
    db::table(TABLE)
        .filter(col("id").eq(id) & col("user_id").eq(user.id))
        .first::<BouquetRow>()
        .await?
        .or_abort(404)
}

/// The bouquet's model, for the stale selection checks.
async fn model(id: i64) -> laravel::Result<Bouquet> {
    Bouquet::query().filter(Bouquet::id.eq(id)).first().await?.or_abort(404)
}

/// The target's name and edit page, and its kind's label (`targetTypeLabel()`).
async fn target(bouquet: &BouquetRow) -> laravel::Result<(Option<(String, String)>, String)> {
    let (table, path, label) = match bouquet.target_type() {
        "custom_playlist" => ("custom_playlists", "custom-playlists", "Custom Playlist"),
        "merged_playlist" => ("merged_playlists", "merged-playlists", "Merged Playlist"),
        _ => ("playlists", "playlists", "Playlist"),
    };
    let found = match bouquet.target_id() {
        Some(id) => db::table(table)
            .filter(col("id").eq(id))
            .value::<String>("name")
            .await?
            .map(|name| (name, format!("/{path}/{id}/edit"))),
        None => None,
    };
    Ok((found, lang::trans(label, &[])))
}

/// The aliases the bouquet is assigned to, by name.
async fn alias_names(id: i64) -> laravel::Result<Vec<String>> {
    db::table("bouquet_playlist_alias")
        .join(
            "playlist_aliases",
            col("playlist_aliases.id").eq(col("bouquet_playlist_alias.playlist_alias_id")),
        )
        .filter(col("bouquet_playlist_alias.bouquet_id").eq(id))
        .order_by(col("bouquet_playlist_alias.id").asc())
        .pluck("playlist_aliases.name")
        .await
}

/// The page.
#[derive(Page)]
#[page("bouquets/Index")]
pub struct Index {
    table: Table,
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let settings = GeneralSettings::load().await?;
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    let records = Bouquet::query().filter(Bouquet::user_id.eq(user.id));
    let (bouquets, sort, pagination) =
        resource::paginate(records, &query, &["name"], &["name", "updated_at"], "id").await?;
    let ids: Vec<i64> = bouquets.iter().map(|bouquet| bouquet.id).collect();
    let rows_by_id: BTreeMap<i64, BouquetRow> = db::table(TABLE)
        .filter(col("id").is_in(ids))
        .get::<BouquetRow>()
        .await?
        .into_iter()
        .map(|bouquet| (bouquet.id, bouquet))
        .collect();
    let allow = lang::trans("Allow", &[]);
    let block = lang::trans("Block", &[]);

    let mut rows = Vec::with_capacity(bouquets.len());
    for found in &bouquets {
        let Some(bouquet) = rows_by_id.get(&found.id) else {
            continue;
        };
        let (target, kind_label) = target(bouquet).await?;
        let selections = bouquet.selections();
        let count = |kind: Kind| filter::selection_names(selections.get(kind.key())).len();
        let aliases = alias_names(bouquet.id).await?;
        let stale = stale_names(found).await?.unwrap_or_default();

        let mut row = Row::new(bouquet.id.to_string());
        row = match &target {
            Some((_, url)) => row.url("target", url.clone()),
            None => row,
        };
        let delete_description = if aliases.is_empty() {
            lang::trans("This bouquet is not assigned to any aliases.", &[])
        } else {
            format!(
                "{} {}",
                lang::trans(
                    "This bouquet is assigned to the following aliases; deleting it removes its groups from their filters:",
                    &[]
                ),
                aliases.join(", ")
            )
        };
        let clean_description = if stale.is_empty() {
            lang::trans("No missing entries found - nothing will be removed.", &[])
        } else {
            format!(
                "{} {}",
                lang::trans("Remove these entries that are no longer selectable?", &[]),
                stale.join(", ")
            )
        };
        rows.push(
            row.cell("name", bouquet.name.clone())
                .description("name", bouquet.description.clone().unwrap_or_default())
                .cell(
                    "kind",
                    if bouquet.is_block() {
                        block.clone()
                    } else {
                        allow.clone()
                    },
                )
                .cell(
                    "target",
                    format!(
                        "{} ({kind_label})",
                        target.as_ref().map_or("N/A", |(name, _)| name.as_str())
                    ),
                )
                .cell(
                    "selection_counts",
                    format!(
                        "{} / {} / {}",
                        count(Kind::Live),
                        count(Kind::Vod),
                        count(Kind::Categories)
                    ),
                )
                .cell("aliases", aliases.len())
                .cell(
                    "updated_at",
                    bouquet
                        .updated_at
                        .map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format)),
                )
                .action(delete_action().confirm("Delete", Some(&delete_description), "Delete"))
                .action(clean_up_action().confirm("Clean up missing", Some(&clean_description), "Confirm")),
        );
    }

    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("name", "Name").sortable(),
            Column::badge("kind", "Type").colors(&[(allow.as_str(), Tone::Success), (block.as_str(), Tone::Danger)]),
            Column::text("target", "Playlist"),
            Column::badge("selection_counts", "Live / VOD / Series"),
            Column::badge("aliases", "Aliases").colors(&[]),
            Column::text("updated_at", "Updated at")
                .sortable()
                .toggleable()
                .hidden(),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::visit("create", "New bouquet", "/aliases/bouquets/create")
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![
            delete_action().confirm("Delete", None, "Delete"),
            Action::visit("edit", "Edit", "/aliases/bouquets/{key}/edit")
                .icon(Icon::Pencil)
                .icon_only(),
            clean_up_action(),
        ],
        bulk_actions: vec![Action::delete("delete", "Delete selected", PATH).confirm(
            "Delete selected",
            Some("Assigned aliases lose these bouquets' groups from their filters."),
            "Delete",
        )],
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: lang::trans("No bouquets", &[]),
    }
    .offer_every_row_action();
    Ok(Index { table }.render())
}

fn delete_action() -> Action {
    Action::delete("delete", "Delete", "/aliases/bouquets/{key}")
        .icon(Icon::Trash2)
        .icon_only()
}

fn clean_up_action() -> Action {
    Action::post("clean_up", "Clean up missing", "/aliases/bouquets/{key}/clean-up").icon(Icon::Sparkles)
}

/// The create and edit page.
#[derive(Page)]
#[page("bouquets/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

/// An unsaved bouquet with the form's defaults.
fn blank(user: &User) -> BouquetRow {
    BouquetRow {
        id: 0,
        user_id: user.id,
        playlist_id: None,
        custom_playlist_id: None,
        merged_playlist_id: None,
        name: String::new(),
        description: None,
        kind: "allow".to_owned(),
        group_selections: None,
        auto_include_new_live: false,
        auto_include_new_vod: false,
        auto_include_live_patterns: None,
        auto_include_vod_patterns: None,
        updated_at: None,
    }
}

/// The user's playlists of a kind, by name.
async fn target_options(user: &User, table: &str) -> laravel::Result<Vec<Choice>> {
    #[derive(db::FromRow)]
    struct Named {
        id: i64,
        name: String,
    }
    let found: Vec<Named> = db::table(table)
        .select(["id", "name"])
        .filter(col("user_id").eq(user.id))
        .order_by(col("name").asc())
        .get()
        .await?;
    Ok(found
        .iter()
        .map(|playlist| Choice::new(&playlist.id.to_string(), &playlist.name))
        .collect())
}

/// A JSON list column's strings.
fn strings(value: &Option<Value>) -> Vec<String> {
    value
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// The form: the bouquet, its target, and (once saved) its pickers.
async fn form(bouquet: &BouquetRow, user: &User) -> laravel::Result<Form> {
    let creating = bouquet.id == 0;
    let mut values: BTreeMap<String, Value> = BTreeMap::from([
        ("name".to_owned(), json!(bouquet.name)),
        ("description".to_owned(), json!(bouquet.description)),
        ("kind".to_owned(), json!(bouquet.kind)),
        ("target_type".to_owned(), json!(bouquet.target_type())),
        (
            "target_id".to_owned(),
            json!(bouquet.target_id().map(|id| id.to_string()).unwrap_or_default()),
        ),
    ]);

    let standard = target_options(user, "playlists").await?;
    let custom = target_options(user, "custom_playlists").await?;
    let merged = target_options(user, "merged_playlists").await?;
    let initial = match bouquet.target_type() {
        "custom_playlist" => custom.clone(),
        "merged_playlist" => merged.clone(),
        _ => standard.clone(),
    };
    let mut sections = vec![
        FormSection::new(
            None,
            vec![
                Field::text("name", "Name")
                    .required()
                    .help("A short name for this bouquet. Unique per playlist."),
                Field::textarea("description", "Description")
                    .column_span_full()
                    .help("Optional description for your reference."),
                Field::buttons(
                    "kind",
                    "Bouquet type",
                    vec![
                        Choice::new("allow", &lang::trans("Allow", &[]))
                            .icon(Icon::CircleCheck)
                            .description(&lang::trans("Aliases using this bouquet include its groups.", &[])),
                        Choice::new("block", &lang::trans("Block", &[]))
                            .icon(Icon::Ban)
                            .description(&lang::trans(
                                "Aliases using this bouquet hide its groups, even when something else allows them.",
                                &[],
                            )),
                    ],
                )
                .required()
                .default("allow")
                .column_span_full(),
            ],
        )
        .columns(2),
        FormSection::new(
            Some("Target Playlist"),
            vec![
                Field::select(
                    "target_type",
                    "Playlist type",
                    [
                        ("playlist", "Standard Playlist"),
                        ("custom_playlist", "Custom Playlist"),
                        ("merged_playlist", "Merged Playlist"),
                    ]
                    .into_iter()
                    .map(|(value, label)| (value.to_owned(), lang::trans(label, &[]))),
                )
                .required()
                .default("playlist")
                .disabled(!creating)
                .sets_on_change(None, &[("target_id", json!(""))]),
                Field::select(
                    "target_id",
                    "Playlist",
                    initial.iter().map(|choice| (choice.value.clone(), choice.label.clone())),
                )
                .required()
                .disabled(!creating)
                .options_when("target_type", "playlist", standard)
                .options_when("target_type", "custom_playlist", custom)
                .options_when("target_type", "merged_playlist", merged)
                .help("The playlist cannot be changed after creation - the selected group names would not exist on another playlist. Create a new bouquet instead."),
            ],
        )
        .columns(2),
    ];

    if !creating && let Some(source) = bouquet.source().await? {
        let stale = stale_names(&model(bouquet.id).await?).await?.unwrap_or_default();
        if !stale.is_empty() {
            sections.push(FormSection::new(
                None,
                vec![
                    Field::callout(
                        "missing_entries",
                        Some("Some saved entries are missing"),
                        format!(
                            "{} {}",
                            lang::trans(
                                "These saved entries are no longer selectable and are kept until they return or you remove them (use the clean up action on the bouquet list):",
                                &[]
                            ),
                            stale.join(", ")
                        ),
                        Tone::Warning,
                    )
                    .column_span_full(),
                ],
            ));
        }
        let (picker_sections, picker_values) = pickers(bouquet, &source).await?;
        sections.extend(picker_sections);
        values.extend(picker_values);
    }

    let tabs = vec![FormTab::new("bouquet", "Bouquet", sections).icon(Icon::Layers)];
    Ok(if creating {
        Form {
            url: PATH.to_owned(),
            method: Method::Post,
            tabs,
            values: values.into_iter().collect(),
            submit_label: lang::trans("Create", &[]),
        }
    } else {
        Form {
            url: format!("{PATH}/{}", bouquet.id),
            method: Method::Put,
            tabs,
            values: values.into_iter().collect(),
            submit_label: lang::trans("Save changes", &[]),
        }
    })
}

/// The Live channel groups, VOD groups and Series categories sections, with their values.
async fn pickers(bouquet: &BouquetRow, source: &Source) -> laravel::Result<(Vec<FormSection>, Vec<(String, Value)>)> {
    let selections = bouquet.selections();
    let merged = matches!(source, Source::Merged(_));
    let auto_include = matches!(source, Source::Standard(_) | Source::Merged(_));
    let mut sections = Vec::new();
    let mut values: Vec<(String, Value)> = Vec::new();
    for kind in Kind::ALL {
        let stored = selections.get(kind.key());
        let candidates = filter::candidates(source, kind).await?;
        let label_of = |value: &str| {
            candidates
                .iter()
                .find(|candidate| candidate.value == value)
                .map_or_else(|| value.to_owned(), |candidate| candidate.label.clone())
        };
        let mut custom_options = Vec::new();
        let picked: Vec<String> = match source {
            Source::Merged(_) => filter::selection_tokens(stored),
            Source::Standard(id) => {
                custom_options = filter::custom_group_options(*id, kind).await?;
                let names = filter::selection_names(stored);
                let custom_picks: Vec<String> = names
                    .iter()
                    .filter(|name| custom_options.iter().any(|option| &option.value == *name))
                    .cloned()
                    .collect();
                values.push((kind.custom_picks(), json!(custom_picks)));
                names.into_iter().filter(|name| !custom_picks.contains(name)).collect()
            }
            Source::Custom { .. } => filter::selection_names(stored),
        };
        let labels: BTreeMap<String, String> = picked.iter().map(|value| (value.clone(), label_of(value))).collect();
        values.push((kind.key().to_owned(), json!(picked)));

        let (heading, label, button, search_heading, column, question) = match kind {
            Kind::Live => (
                "Live channel groups",
                "Live groups",
                "Select live groups",
                "Search live groups",
                "Group Name",
                "Are you sure you want to clear all selected live groups?",
            ),
            Kind::Vod => (
                "VOD groups",
                "VOD groups",
                "Select VOD groups",
                "Search VOD groups",
                "Group Name",
                "Are you sure you want to clear all selected VOD groups?",
            ),
            Kind::Categories => (
                "Series categories",
                "Series categories",
                "Select series categories",
                "Search series categories",
                "Category Name",
                "Are you sure you want to clear all selected series categories?",
            ),
        };
        let (allow_help, block_help) = match (kind, merged) {
            (Kind::Live, false) => (
                "Aliases using this bouquet will include live channels from these groups.",
                "Aliases using this bouquet will hide live channels from these groups.",
            ),
            (Kind::Live, true) => (
                "Aliases using this bouquet will include live channels from these groups. Each selection is scoped to the source playlist it was picked from.",
                "Aliases using this bouquet will hide live channels from these groups. Each selection is scoped to the source playlist it was picked from.",
            ),
            (Kind::Vod, false) => (
                "Aliases using this bouquet will include VOD channels from these groups.",
                "Aliases using this bouquet will hide VOD channels from these groups.",
            ),
            (Kind::Vod, true) => (
                "Aliases using this bouquet will include VOD channels from these groups. Each selection is scoped to the source playlist it was picked from.",
                "Aliases using this bouquet will hide VOD channels from these groups. Each selection is scoped to the source playlist it was picked from.",
            ),
            (Kind::Categories, false) => (
                "Aliases using this bouquet will include series from these categories.",
                "Aliases using this bouquet will hide series from these categories.",
            ),
            (Kind::Categories, true) => (
                "Aliases using this bouquet will include series from these categories. Each selection is scoped to the source playlist it was picked from.",
                "Aliases using this bouquet will hide series from these categories. Each selection is scoped to the source playlist it was picked from.",
            ),
        };
        let mut fields = vec![
            Field::table_select(
                kind.key(),
                label,
                format!("{PATH}/{}/picker/{}", bouquet.id, kind.slug()),
                vec![TableSelectColumn::new("name", column).sortable()],
                labels,
                button,
                search_heading,
            )
            .clearable(question)
            .column_span_full()
            .help(allow_help)
            .help_when_all(&[("kind", json!("block"))], block_help),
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
        if auto_include && kind != Kind::Categories {
            let (toggle, toggle_label, toggle_help, patterns, patterns_label, samples, on, stored_patterns) = if kind
                == Kind::Live
            {
                (
                    "auto_include_new_live",
                    "Automatically include new live groups",
                    "Newly appearing live groups from the provider are automatically added to this bouquet on sync, in addition to the groups selected above.",
                    "auto_include_live_patterns",
                    "Only include new live groups matching",
                    "groups",
                    bouquet.auto_include_new_live,
                    strings(&bouquet.auto_include_live_patterns),
                )
            } else {
                (
                    "auto_include_new_vod",
                    "Automatically include new VOD groups",
                    "Newly appearing VOD groups from the provider are automatically added to this bouquet on sync, in addition to the groups selected above.",
                    "auto_include_vod_patterns",
                    "Only include new VOD groups matching",
                    "vod_groups",
                    bouquet.auto_include_new_vod,
                    strings(&bouquet.auto_include_vod_patterns),
                )
            };
            values.push((toggle.to_owned(), json!(on)));
            values.push((patterns.to_owned(), json!(stored_patterns)));
            fields.extend([
                Field::toggle(toggle, toggle_label).column_span_full().help(toggle_help),
                Field::tags(patterns, patterns_label, &[])
                    .placeholder("e.g. ^FR\\|")
                    .regex_tester(RegexTester::new("u", samples))
                    .visible_when(toggle)
                    .column_span_full()
                    .help("Optional regex patterns (case-sensitive, no delimiters). When set, only new groups whose name matches at least one pattern are added. Leave empty to add every new group. Press [tab] or [return] to add item."),
            ]);
        }
        sections.push(FormSection::new(Some(heading), fields));
    }
    Ok((sections, values))
}

pub async fn create(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    Ok(Edit {
        title: lang::trans("New bouquet", &[]),
        actions: Vec::new(),
        form: form(&blank(&user), &user).await?,
    }
    .render())
}

pub async fn edit(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<laravel::inertia::Page> {
    let bouquet = find(&user, id).await?;
    Ok(Edit {
        title: bouquet.name.clone(),
        actions: vec![
            Action::delete("delete", "Delete", format!("{PATH}/{id}?to=index"))
                .icon(Icon::Trash2)
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
        ],
        form: form(&bouquet, &user).await?,
    }
    .render())
}

/// The form's fields, each sent only while it's drawn.
#[laravel::input]
#[validate(anyone)]
pub struct BouquetForm {
    #[validate(required, max_length(255), label = "Name")]
    name: Sometimes<String>,
    description: Sometimes<Option<String>>,
    #[validate(required, one_of(["allow", "block"]), label = "Bouquet type")]
    kind: Sometimes<String>,
    #[validate(
        required,
        one_of(["playlist", "custom_playlist", "merged_playlist"]),
        label = "Playlist type"
    )]
    target_type: Sometimes<String>,
    #[validate(required, label = "Playlist")]
    target_id: Sometimes<String>,
    selected_groups: Sometimes<Vec<String>>,
    selected_vod_groups: Sometimes<Vec<String>>,
    selected_categories: Sometimes<Vec<String>>,
    custom_group_picks_selected_groups: Sometimes<Vec<String>>,
    custom_group_picks_selected_vod_groups: Sometimes<Vec<String>>,
    custom_group_picks_selected_categories: Sometimes<Vec<String>>,
    auto_include_new_live: Sometimes<bool>,
    auto_include_new_vod: Sometimes<bool>,
    #[validate(ValidRegexPattern, label = "Only include new live groups matching")]
    auto_include_live_patterns: Sometimes<Vec<String>>,
    #[validate(ValidRegexPattern, label = "Only include new VOD groups matching")]
    auto_include_vod_patterns: Sometimes<Vec<String>>,
}

impl BouquetForm {
    fn picks(&self, kind: Kind) -> (&Sometimes<Vec<String>>, &Sometimes<Vec<String>>) {
        match kind {
            Kind::Live => (&self.selected_groups, &self.custom_group_picks_selected_groups),
            Kind::Vod => (&self.selected_vod_groups, &self.custom_group_picks_selected_vod_groups),
            Kind::Categories => (&self.selected_categories, &self.custom_group_picks_selected_categories),
        }
    }
}

/// A field's message, by `key`, for `label`.
fn message(key: &str, label: &str) -> String {
    let attribute = lang::trans(label, &[]);
    lang::trans(key, &[("attribute", &attribute)])
}

/// The form's values onto a copy of the bouquet (a blank one, creating), once every check passes.
async fn prepare(user: &User, bouquet: &BouquetRow, input: BouquetForm) -> laravel::Result<BouquetRow> {
    let mut after = bouquet.clone();
    let mut errors = InvalidInput::new();
    let creating = bouquet.id == 0;

    if let Sometimes::Present(name) = &input.name {
        after.name = name.clone();
    }
    if let Sometimes::Present(description) = &input.description {
        after.description = description.clone().filter(|description| !description.is_empty());
    }
    if let Sometimes::Present(kind) = &input.kind {
        after.kind = kind.clone();
    }

    // The target: one of the user's own, set once (`disabledOn('edit')`)
    if creating {
        match (&input.target_type, &input.target_id) {
            (Sometimes::Present(kind), Sometimes::Present(id)) => {
                let table = match kind.as_str() {
                    "custom_playlist" => "custom_playlists",
                    "merged_playlist" => "merged_playlists",
                    _ => "playlists",
                };
                let id: Option<i64> = id.parse().ok();
                let owned = match id {
                    Some(id) => {
                        db::table(table)
                            .filter(col("id").eq(id) & col("user_id").eq(user.id))
                            .exists()
                            .await?
                    }
                    None => false,
                };
                if owned {
                    after.playlist_id = id.filter(|_| table == "playlists");
                    after.custom_playlist_id = id.filter(|_| table == "custom_playlists");
                    after.merged_playlist_id = id.filter(|_| table == "merged_playlists");
                } else {
                    errors.add(
                        "target_id".to_owned(),
                        message("The selected :attribute is invalid.", "Playlist"),
                    );
                }
            }
            _ => {
                errors.add(
                    "target_id".to_owned(),
                    message("The :attribute field is required.", "Playlist"),
                );
            }
        }
    }

    // `Rule::unique('bouquets', 'name')` per user and target
    let (column, target) = match after.target_type() {
        "custom_playlist" => ("custom_playlist_id", after.custom_playlist_id),
        "merged_playlist" => ("merged_playlist_id", after.merged_playlist_id),
        _ => ("playlist_id", after.playlist_id),
    };
    if !after.name.is_empty()
        && let Some(target) = target
        && db::table(TABLE)
            .filter(
                col("user_id").eq(user.id)
                    & col(column).eq(target)
                    & col("name").eq(after.name.as_str())
                    & col("id").ne(bouquet.id),
            )
            .exists()
            .await?
    {
        errors.add(
            "name".to_owned(),
            message("The :attribute has already been taken.", "Name"),
        );
    }
    if !errors.is_empty() {
        return Err(errors.into());
    }

    if !creating && let Some(source) = after.source().await? {
        let mut selections = after.selections();
        for kind in Kind::ALL {
            let (picks, custom) = input.picks(kind);
            let Sometimes::Present(picks) = picks else { continue };
            let offered: Vec<String> = filter::candidates(&source, kind)
                .await?
                .into_iter()
                .map(|candidate| candidate.value)
                .collect();
            // Picks no longer on the target stay until cleaned up (`staleSelectionNames()`)
            let kept_stale: Vec<String> = match &source {
                Source::Merged(_) => filter::selection_tokens(selections.get(kind.key())),
                _ => filter::selection_names(selections.get(kind.key())),
            };
            let mut chosen: Vec<String> = Vec::new();
            for value in picks {
                if (offered.contains(value) || kept_stale.contains(value)) && !chosen.contains(value) {
                    chosen.push(value.clone());
                }
            }
            if let (Source::Standard(id), Sometimes::Present(custom)) = (&source, custom) {
                let options = filter::custom_group_options(*id, kind).await?;
                for value in custom {
                    if options.iter().any(|option| &option.value == value) && !chosen.contains(value) {
                        chosen.push(value.clone());
                    }
                }
            }
            let stored: Value = match &source {
                Source::Merged(_) => {
                    Value::Array(chosen.iter().filter_map(|token| filter::token_pair(token)).collect())
                }
                _ => json!(chosen),
            };
            selections.insert(kind.key().to_owned(), stored);
        }
        after.group_selections = Some(Value::Object(selections));
        if let Sometimes::Present(on) = input.auto_include_new_live {
            after.auto_include_new_live = on;
        }
        if let Sometimes::Present(on) = input.auto_include_new_vod {
            after.auto_include_new_vod = on;
        }
        if let Sometimes::Present(patterns) = &input.auto_include_live_patterns {
            after.auto_include_live_patterns = Some(json!(patterns));
        }
        if let Sometimes::Present(patterns) = &input.auto_include_vod_patterns {
            after.auto_include_vod_patterns = Some(json!(patterns));
        }
    }
    Ok(after)
}

/// A JSON column's value, as PHP's array cast encodes it.
fn json_value(value: &Value) -> db::Raw {
    let encoded = crate::support::json::json_encode(value);
    db::raw!("{encoded}::json")
}

/// Create it, then on to its edit page for the pickers.
pub async fn store(Authenticated(user): Authenticated<User>, request: Request) -> laravel::Result<Redirect> {
    let input: BouquetForm = request.validate().await?;
    let after = prepare(&user, &blank(&user), input).await?;
    let now = fresh_timestamp().await?;
    let id: i64 = db::table(TABLE)
        .insert_get_id(
            Values::new()
                .set("user_id", user.id)
                .set("playlist_id", after.playlist_id)
                .set("custom_playlist_id", after.custom_playlist_id)
                .set("merged_playlist_id", after.merged_playlist_id)
                .set("name", after.name.as_str())
                .set("description", after.description.clone())
                .set("kind", after.kind.as_str())
                .set("group_selections", json_value(&json!([])))
                .set("auto_include_new_live", false)
                .set("auto_include_new_vod", false)
                .set("created_at", now)
                .set("updated_at", now),
            "id",
        )
        .await?;
    toast("success", "Created", None)?;
    Ok(Redirect::to(format!("{PATH}/{id}/edit")))
}

pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<Redirect> {
    let before = find(&user, id).await?;
    let input: BouquetForm = request.validate().await?;
    let after = prepare(&user, &before, input).await?;

    let mut values = Values::new();
    let mut changed = false;
    macro_rules! set {
        ($column:ident) => {
            if before.$column != after.$column {
                values = values.set(stringify!($column), after.$column.clone());
                changed = true;
            }
        };
    }
    set!(name);
    set!(description);
    set!(kind);
    set!(auto_include_new_live);
    set!(auto_include_new_vod);
    let selections_changed = before.group_selections != after.group_selections;
    for (column, before_value, after_value) in [
        ("group_selections", &before.group_selections, &after.group_selections),
        (
            "auto_include_live_patterns",
            &before.auto_include_live_patterns,
            &after.auto_include_live_patterns,
        ),
        (
            "auto_include_vod_patterns",
            &before.auto_include_vod_patterns,
            &after.auto_include_vod_patterns,
        ),
    ] {
        if before_value != after_value
            && let Some(after_value) = after_value
        {
            values = values.set(column, json_value(after_value));
            changed = true;
        }
    }
    if changed {
        db::table(TABLE)
            .filter(col("id").eq(id))
            .update(values.set("updated_at", fresh_timestamp().await?))
            .await?;
        // `Bouquet::updated`: attached aliases' guides followed the old selection
        if selections_changed {
            clear_alias_epg_caches(id).await?;
        }
    }
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

/// A picker's rows, over the bouquet's target.
pub async fn picker_rows(
    Authenticated(user): Authenticated<User>,
    Params((id, kind)): Params<(i64, String)>,
    Valid(query): Valid<TableSelectQuery>,
) -> laravel::Result<Json<TableSelectPage>> {
    let bouquet = find(&user, id).await?;
    let kind = Kind::parse(&kind).or_abort(404)?;
    let source = bouquet.source().await?.or_abort(404)?;
    Ok(Json(filter::picker_page(
        filter::candidates(&source, kind).await?,
        &query,
    )))
}

/// Clean up missing (`removeStaleSelectionNames()`).
pub async fn clean_up(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    find(&user, id).await?;
    remove_stale(model(id).await?, fresh_timestamp().await?).await?;
    toast("success", "Missing entries removed", None)?;
    Ok(Redirect::back())
}

/// `Bouquet::deleting`: the attached aliases' guides are cleared while they're still attached
/// (the pivot rows cascade).
async fn delete(id: i64) -> laravel::Result<()> {
    clear_alias_epg_caches(id).await?;
    db::table(TABLE).filter(col("id").eq(id)).delete().await?;
    Ok(())
}

pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<AfterDelete>,
) -> laravel::Result<Redirect> {
    find(&user, id).await?;
    delete(id).await?;
    toast("success", "Deleted", None)?;
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to(PATH),
        _ => Redirect::back(),
    })
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    let owned: Vec<i64> = db::table(TABLE)
        .filter(col("id").is_in(ids) & col("user_id").eq(user.id))
        .pluck("id")
        .await?;
    for id in owned {
        delete(id).await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
