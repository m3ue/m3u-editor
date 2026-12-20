//! Merged EPGs (`App\Filament\Resources\MergedEpgs\MergedEpgResource`): EPGs whose guide joins
//! several of the user's EPGs (`merged_epg_epg`, in priority order), with the list's process,
//! download, reset and delete actions, the Auto Sync switch, and the create and edit form. Its
//! view page is `view`'s.

pub(super) mod view;

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::ZonedDateTime;
use laravel::time::tz::TimeZone;
use laravel::validation::{Field as InputField, RuleError, ValidationRule};
use laravel_rust_wayfinder::Page;
use serde_json::json;

use super::epgs::media_flow_proxy;
use crate::epg::actions;
use crate::http::handlers::ui::resource::list::{ActionFrom, Selected, fresh_timestamp, status_label};
use crate::http::handlers::ui::resource::rules::Cron;
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, Row, Table, TableQuery, Tone, Variant, toast,
};
use crate::jobs::ProcessEpgImport;
use crate::models::{Epg, User};
use crate::support::settings::GeneralSettings;
use crate::support::url::urlencode;
use crate::support::{lang, php_date_format};

const SEARCHABLE: &[&str] = &["id", "name"];

const SORTABLE: &[&str] = &[
    "id",
    "name",
    "channel_count",
    "status",
    "progress",
    "auto_sync",
    "synced",
    "sync_interval",
];

/// The merged EPGs.
#[derive(Page)]
#[page("merged-epgs/Index")]
pub struct Index {
    table: Table,
}

/// The user's merged EPGs (`getEloquentQuery()`).
fn owned(user: &User) -> laravel::db::Builder<Epg> {
    Epg::query().filter(Epg::user_id.eq(user.id) & Epg::is_merged.eq(true))
}

pub async fn index(
    user: Authenticated<User>,
    Query(query): Query<TableQuery>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    let (epgs, sort, pagination) = resource::paginate(owned(&user), &query, SEARCHABLE, SORTABLE, "id").await?;
    let sources = source_ids(&epgs.iter().map(|epg| epg.id).collect::<Vec<_>>()).await?;

    let format_zoned = |at: &ZonedDateTime| php_date_format::format(at, &date_format);
    let media_flow = media_flow_proxy(&settings);
    let root = crate::http::base_url::root_url(&request);
    let mut processing = false;
    let rows = epgs
        .iter()
        .map(|epg| {
            processing |= epg.status == "processing";
            let picked = sources.get(&epg.id).cloned().unwrap_or_default();
            let next_sync = epg
                .auto_sync
                .then(|| crate::support::cron::next_sync(epg.sync_interval.as_deref().unwrap_or_default(), &timezone))
                .flatten();
            // The columns hold the editor's wall clock, which reads back as UTC
            let synced = epg.synced.map(|at| format_zoned(&at.to_zoned_datetime(TimeZone::UTC)));
            let uuid = epg.uuid.to_string();
            let mut row = Row::new(epg.id.to_string())
                .cell("id", epg.id)
                .cell("name", epg.name.clone())
                .cell("source_epgs_count", picked.len())
                .cell("channel_count", epg.channel_count)
                .cell("status", status_label(&epg.status))
                .cell("progress", epg.progress)
                .cell("auto_sync", epg.auto_sync)
                .cell("synced", synced)
                .cell(
                    "sync_interval",
                    next_sync.map_or_else(|| "N/A".to_owned(), |next| format_zoned(&next)),
                )
                .value("name", epg.name.clone())
                .value(
                    "source_epgs",
                    json!(picked.iter().map(ToString::to_string).collect::<Vec<_>>()),
                )
                .value("auto_sync", epg.auto_sync)
                .value("sync_interval", epg.sync_interval.clone())
                .url("download", format!("/epgs/{uuid}/epg.xml"))
                .actions(&["process", "download", "mediaflow", "reset", "delete", "edit", "view"]);
            if let Some((proxy, password)) = &media_flow {
                let file = urlencode(&format!("{root}/epgs/{uuid}/epg.xml"));
                row = row.url(
                    "mediaflow",
                    format!("{proxy}/proxy/epg?d={file}&api_password={password}"),
                );
            }
            if epg.status == "processing" {
                row = row.disable("process").unselectable();
            }
            row
        })
        .collect();

    let choices = source_choices(&user).await?;
    let timezone_name = settings.timezone_name();
    let mut menu = vec![
        Action::post("process", "Process", "/merged-epgs/{key}/process")
            .icon(Icon::RefreshCw)
            .confirm("Process", Some("Process merged EPG now?"), "Yes, process now"),
        Action::link("download", "Download EPG", "").icon(Icon::Download),
    ];
    if media_flow.is_some() {
        menu.push(Action::link("mediaflow", "MediaFlow Proxy EPG", "").icon(Icon::Download));
    }
    menu.extend([
        Action::post("reset", "Reset status", "/merged-epgs/{key}/reset")
            .icon(Icon::RotateCcw)
            .confirm(
                "Reset status",
                Some(
                    "Reset EPG status so it can be processed again. Only perform this action if you are having problems with the EPG syncing.",
                ),
                "Yes, reset now",
            ),
        Action::delete("delete", "Delete", "/merged-epgs/{key}").confirm(
            "Delete",
            Some("Are you sure you would like to do this?"),
            "Delete",
        ),
    ]);

    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("id", "ID").sortable().toggleable(),
            Column::text("name", "Name").sortable(),
            Column::text("source_epgs_count", "Source EPGs"),
            Column::text("channel_count", "Channels").sortable().toggleable(),
            Column::badge("status", "Status").sortable().toggleable().colors(&[
                ("Pending", Tone::Gray),
                ("Processing", Tone::Warning),
                ("Completed", Tone::Success),
                ("Failed", Tone::Danger),
                ("Cancelled", Tone::Gray),
            ]),
            Column::progress("progress", "Sync Progress")
                .sortable()
                .toggleable()
                .tooltip("Progress of merged EPG import/sync"),
            Column::toggle("auto_sync", "Auto Sync", "/merged-epgs/{key}/flags")
                .sortable()
                .toggleable()
                .tooltip("Toggle auto-sync status"),
            Column::text("synced", "Last Synced").sortable().toggleable(),
            Column::text("sync_interval", "Next Sync").sortable().toggleable(),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![form_fields(
            Action::post("create", "New Merged EPG", "/merged-epgs")
                .icon(Icon::Plus)
                .variant(Variant::Default)
                .confirm("Create Merged EPG", None, "Create"),
            &choices,
            &timezone_name,
        )],
        row_actions: vec![
            Action::group("actions", "Actions", menu),
            form_fields(
                Action::put("edit", "Edit", "/merged-epgs/{key}")
                    .icon(Icon::Pencil)
                    .icon_only()
                    .confirm("Edit Merged EPG", None, "Save changes"),
                &choices,
                &timezone_name,
            ),
            Action::visit("view", "View", "/merged-epgs/{key}")
                .icon(Icon::Eye)
                .icon_only(),
        ],
        bulk_actions: vec![
            Action::post("process", "Process selected", "/merged-epgs/process")
                .icon(Icon::RefreshCw)
                .confirm(
                    "Process selected",
                    Some("Process the selected merged EPG(s) now?"),
                    "Yes, process now",
                ),
            Action::delete("delete", "Delete selected", "/merged-epgs").confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        record_action: None,
        // `RefreshesOnSyncActivity`: quicker while one syncs
        poll: Some(if processing { 3 } else { 10 }),
        select_all: None,
        filters: Vec::new(),
        empty: "No merged EPGs".to_owned(),
    };
    Ok(Index { table }.render())
}

/// `getForm()`.
fn form_fields(action: Action, choices: &[Choice], timezone_name: &str) -> Action {
    action
        .field(
            Field::text("name", "Name")
                .required()
                .help("Enter the name of the merged EPG. Internal use only."),
        )
        .field(
            Field::multi_select("source_epgs", "Source EPGs", choices.to_vec())
                .reorderable()
                .required()
                .info("Select 2 or more source EPGs to merge into a single EPG output. Duplicates will be ignored based on channel name and number.")
                .help("Drag to re-order the assigned EPG sources. The first will be given the highest priority."),
        )
        .field(
            Field::toggle("auto_sync", "Automatically sync merged EPG")
                .on()
                .help("When enabled, the merged EPG will be automatically regenerated at the specified interval."),
        )
        .field(
            Field::cron("sync_interval", "Sync Schedule")
                .default(actions::DEFAULT_SYNC_INTERVAL)
                .placeholder("0 */6 * * *")
                .suffix(timezone_name)
                .visible_when("auto_sync"),
        )
}

/// The user's EPGs that may be merged (not merged ones), by name.
async fn source_choices(user: &User) -> laravel::Result<Vec<Choice>> {
    Ok(Epg::query()
        .filter(Epg::user_id.eq(user.id) & Epg::is_merged.eq(false))
        .order_by(Epg::name.asc())
        .get()
        .await?
        .into_iter()
        .map(|epg| Choice::new(&epg.id.to_string(), &epg.name))
        .collect())
}

/// Each merged EPG's sources, in priority order (`loadStateFromRelationshipsUsing()`, which
/// leaves out the merged EPG itself).
async fn source_ids(merged: &[i64]) -> laravel::Result<BTreeMap<i64, Vec<i64>>> {
    if merged.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows: Vec<(i64, i64)> = db::table("merged_epg_epg")
        .filter(col("merged_epg_id").is_in(merged.to_vec()))
        .order_by(col("sort_order").asc())
        .select(["merged_epg_id", "epg_id"])
        .get::<(i64, i64)>()
        .await?;
    let mut sources: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for (merged_id, epg_id) in rows {
        if merged_id != epg_id {
            sources.entry(merged_id).or_default().push(epg_id);
        }
    }
    Ok(sources)
}

#[laravel::input]
#[validate(anyone)]
pub struct MergedEpgForm {
    #[validate(required, max_length(255))]
    name: String,
    #[validate(required, SourceEpgs, label = "Source EPGs")]
    source_epgs: Vec<String>,
    #[serde(default)]
    auto_sync: bool,
    #[validate(Cron, label = "Sync Schedule")]
    sync_interval: Option<String>,
}

const MIN_ITEMS: &str = "The :attribute field must have at least 2 items.";

/// `->required()->minItems(2)` over the user's own unmerged EPGs (the relationship's query).
struct SourceEpgs;

impl ValidationRule for SourceEpgs {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        let Some(picked) = field.value.and_then(|value| value.as_array()) else {
            return Ok(());
        };
        if picked.len() < 2 {
            return Err(field.reject(MIN_ITEMS));
        }
        Ok(())
    }
}

impl MergedEpgForm {
    /// The picked EPGs in order, once each, that are the user's to merge.
    async fn sources(&self, user: &User) -> laravel::Result<Vec<i64>> {
        let mut picked: Vec<i64> = Vec::new();
        for id in self.source_epgs.iter().filter_map(|id| id.parse::<i64>().ok()) {
            if id > 0 && !picked.contains(&id) {
                picked.push(id);
            }
        }
        let allowed: Vec<i64> = Epg::query()
            .filter(Epg::user_id.eq(user.id) & Epg::is_merged.eq(false) & Epg::id.is_in(picked.clone()))
            .pluck(Epg::id)
            .await?;
        picked.retain(|id| allowed.contains(id));
        if picked.len() < 2 {
            laravel::validation::invalid!(source_epgs => lang::trans(MIN_ITEMS, &[("attribute", &lang::trans("Source EPGs", &[]))]));
        }
        Ok(picked)
    }

    fn sync_interval(&self) -> Option<String> {
        self.sync_interval
            .clone()
            .filter(|interval| !interval.trim().is_empty())
    }
}

/// `saveRelationshipsUsing()`: the sources, ranked by their order.
async fn sync_sources(merged_id: i64, sources: &[i64]) -> laravel::Result<()> {
    db::table("merged_epg_epg")
        .filter(col("merged_epg_id").eq(merged_id))
        .delete()
        .await?;
    for (index, epg_id) in sources.iter().enumerate() {
        db::table("merged_epg_epg")
            .insert(
                Values::new()
                    .set("merged_epg_id", merged_id)
                    .set("epg_id", *epg_id)
                    .set("sort_order", index as i64),
            )
            .await?;
    }
    Ok(())
}

/// "New Merged EPG": the EPG, its sources, then a forced import (`ListMergedEpgs`' `after()`).
/// `EpgListener::handleEpgCreated()` skips a merged EPG that has no sources yet, as Filament
/// saves them after creating the row, so there's no first import or `created` post process.
pub async fn store(user: Authenticated<User>, Valid(input): Valid<MergedEpgForm>) -> laravel::Result<Redirect> {
    let sources = input.sources(&user).await?;
    let mut epg = super::epgs::form::new_epg(&user);
    epg.name = input.name.clone();
    epg.is_merged = Some(true);
    epg.auto_sync = input.auto_sync;
    epg.sync_interval = input.sync_interval();
    let id = actions::create(&epg, fresh_timestamp().await?).await?;
    sync_sources(id, &sources).await?;
    ProcessEpgImport::new(id, true).dispatch().await?;
    toast("success", "Created", None)?;
    Ok(Redirect::back())
}

/// "Edit": its name, schedule and sources.
pub async fn update(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<MergedEpgForm>,
) -> laravel::Result<Redirect> {
    let before = find(&user, id).await?;
    let sources = input.sources(&user).await?;
    let mut after = before.clone();
    after.name = input.name.clone();
    after.auto_sync = input.auto_sync;
    // A hidden schedule keeps its value
    if input.auto_sync {
        after.sync_interval = input.sync_interval();
    }
    actions::update(&before, &after, fresh_timestamp().await?).await?;
    sync_sources(id, &sources).await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

async fn find(user: &User, id: i64) -> laravel::Result<Epg> {
    owned(user).find(id).await?.or_abort(404)
}

async fn selected(user: &User, keys: &[String]) -> laravel::Result<Vec<Epg>> {
    let ids: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    owned(user).filter(Epg::id.is_in(ids)).get().await
}

/// "Process".
pub async fn process(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(from): Query<ActionFrom>,
) -> laravel::Result<Redirect> {
    let epg = find(&user, id).await?;
    laravel::abort_if(epg.status == "processing", 403)?;
    actions::process(&epg, fresh_timestamp().await?).await?;
    // `ViewMergedEpg` says the page it stays on updates
    let body = if from.view() {
        "Merged EPG is being processed in the background. The view will update when complete."
    } else {
        "Merged EPG is being processed in the background. You will be notified on completion."
    };
    toast("success", "Merged EPG is processing", Some(&lang::get(body)))?;
    Ok(Redirect::back())
}

/// "Process selected".
pub async fn process_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let now = fresh_timestamp().await?;
    for epg in selected(&user, &input.keys).await? {
        if epg.status != "processing" {
            actions::process(&epg, now).await?;
        }
    }
    toast(
        "success",
        "Selected merged EPGs are processing",
        Some(&lang::get(
            "The selected merged EPGs are being processed in the background.",
        )),
    )?;
    Ok(Redirect::back())
}

/// "Reset status".
pub async fn reset(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let epg = find(&user, id).await?;
    actions::reset(&epg, fresh_timestamp().await?).await?;
    toast(
        "success",
        "EPG status reset",
        Some(&lang::get("EPG status has been reset.")),
    )?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    auto_sync: Option<bool>,
}

/// The Auto Sync switch.
pub async fn flags(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let epg = find(&user, id).await?;
    if let Some(value) = input.auto_sync {
        actions::set_auto_sync(&epg, value, fresh_timestamp().await?).await?;
    }
    Ok(Redirect::back())
}

/// "Delete".
pub async fn destroy(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let epg = find(&user, id).await?;
    actions::delete(&epg).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// "Delete selected": the selected ones that aren't processing.
pub async fn destroy_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    for epg in selected(&user, &input.keys).await? {
        if epg.status != "processing" {
            actions::delete(&epg).await?;
        }
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
