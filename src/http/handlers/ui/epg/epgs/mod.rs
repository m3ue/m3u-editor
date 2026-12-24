//! EPGs (`App\Filament\Resources\Epgs\EpgResource`): the user's EPG sources (merged EPGs are
//! their own page), with their counts and sync and cache progress, and the actions that
//! process, cache, reset, download and delete them, and their Auto Sync switch.

pub(super) mod form;
pub(in crate::http::handlers::ui::epg) mod view;

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::time::tz::TimeZone;
use laravel::time::{Timestamp, ZonedDateTime};
use laravel_rust_wayfinder::Page;

use crate::epg::actions;
use crate::http::handlers::ui::resource::list::{
    ActionFrom, AfterDelete, Selected, fresh_timestamp, status_label, sync_time,
};
use crate::http::handlers::ui::resource::{self, Action, Column, Icon, Row, Table, TableQuery, Tone, Variant, toast};
use crate::models::{Epg, User};
use crate::support::php_date_format;
use crate::support::settings::GeneralSettings;
use crate::support::url::urlencode;
use laravel::lang;

/// The columns the search box reads.
const SEARCHABLE: &[&str] = &["id", "name", "url"];

/// The columns that sort by their own value.
const SORTABLE: &[&str] = &[
    "id",
    "name",
    "status",
    "progress",
    "cache_progress",
    "sd_progress",
    "is_cached",
    "auto_sync",
    "synced",
    "sync_interval",
    "sync_time",
    "cache_time",
    "created_at",
    "updated_at",
];

/// The EPGs.
#[derive(Page)]
#[page("epgs/Index")]
pub struct Index {
    table: Table,
}

/// The user's EPGs, less the merged ones (`getEloquentQuery()`).
fn owned(user: &User) -> laravel::db::Builder<Epg> {
    Epg::query().filter(Epg::user_id.eq(user.id) & Epg::is_merged.eq(false))
}

pub async fn index(
    user: Authenticated<User>,
    Query(query): Query<TableQuery>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());

    let mut records = owned(&user).with_count(Epg::channels);
    let sorted = [SORTABLE, &["channels_count"]].concat();
    let sort = query.sort(&sorted);
    let mut page_query = query.clone();
    // The count column sorts by the relationship's count, which `paginate` can't name
    if let Some(sort) = sort.as_ref().filter(|sort| sort.column == "channels_count") {
        records = records.order_by(match sort.direction {
            resource::Direction::Asc => Epg::channels.count().asc(),
            resource::Direction::Desc => Epg::channels.count().desc(),
        });
        page_query.sort = None;
    }
    let (epgs, _, pagination) = resource::paginate(records, &page_query, SEARCHABLE, SORTABLE, "id").await?;

    let format_zoned = |at: &ZonedDateTime| php_date_format::format(at, &date_format);
    // The columns hold the editor's wall clock, which reads back as UTC
    let formatted = |at: Option<Timestamp>| at.map(|at| format_zoned(&at.to_zoned_datetime(TimeZone::UTC)));
    let mut processing = false;
    let mut rows = Vec::with_capacity(epgs.len());
    for epg in &epgs {
        processing |= epg.status == "processing";
        rows.push(row(epg, &formatted, &format_zoned, &timezone).await?);
    }

    let media_flow = media_flow_proxy(&settings);
    let mut menu = vec![
        Action::post("process", "Process", "/epgs/{key}/process")
            .icon(Icon::RefreshCw)
            .confirm("Process", Some("Process EPG now?"), "Yes, process now"),
        Action::post("cache", "Generate Cache", "/epgs/{key}/cache")
            .icon(Icon::Shrink)
            .confirm(
                "Generate Cache",
                Some("Generate EPG Cache now? This will create a cache for the EPG data."),
                "Yes, generate cache now",
            ),
        Action::link("download", "Download EPG", "").icon(Icon::Download),
    ];
    if media_flow.is_some() {
        menu.push(Action::link("mediaflow", "MediaFlow Proxy EPG", "").icon(Icon::Download));
    }
    menu.extend([
        Action::post("reset", "Reset status", "/epgs/{key}/reset")
            .icon(Icon::RotateCcw)
            .confirm(
                "Reset status",
                Some(
                    "Reset EPG status so it can be processed again. Only perform this action if you are having problems with the EPG syncing.",
                ),
                "Yes, reset now",
            ),
        Action::post("retry_sd_login", "Retry SchedulesDirect Login", "/epgs/{key}/retry-sd-login")
            .icon(Icon::KeyRound)
            .confirm(
                "Retry SchedulesDirect Login",
                Some("SchedulesDirect rejected this account's login. Retry it now?"),
                "Yes, retry login",
            ),
        Action::delete("delete", "Delete", "/epgs/{key}").confirm(
            "Delete",
            Some("Are you sure you would like to do this?"),
            "Delete",
        ),
    ]);
    // The EPG file's links (by uuid), MediaFlow's carrying its absolute URL
    let root = crate::http::base_url::root_url(&request);
    let rows = rows
        .into_iter()
        .map(|(row, uuid)| {
            let row = row.url("download", format!("/epgs/{uuid}/epg.xml"));
            match &media_flow {
                Some((proxy, password)) => {
                    let file = urlencode(&format!("{root}/epgs/{uuid}/epg.xml"));
                    row.url(
                        "mediaflow",
                        format!("{proxy}/proxy/epg?d={file}&api_password={password}"),
                    )
                }
                None => row,
            }
        })
        .collect();

    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: columns(),
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::visit("create", "New EPG", "/epgs/create")
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![
            Action::group("actions", "Actions", menu),
            Action::visit("edit", "Edit", "/epgs/{key}/edit")
                .icon(Icon::Pencil)
                .icon_only(),
            Action::visit("view", "View", "/epgs/{key}").icon(Icon::Eye).icon_only(),
        ],
        bulk_actions: vec![
            Action::post("process", "Process selected", "/epgs/process")
                .icon(Icon::RefreshCw)
                .confirm(
                    "Process selected",
                    Some("Process the selected epg(s) now?"),
                    "Yes, process now",
                ),
            Action::post("cache", "Generate Cache", "/epgs/cache")
                .icon(Icon::Shrink)
                .confirm(
                    "Generate Cache",
                    Some("Generate EPG Cache now? This will create a cache for the EPG data."),
                    "Yes, generate cache now",
                ),
            Action::delete("delete", "Delete selected", "/epgs").confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        record_action: None,
        // `RefreshesOnSyncActivity`: quicker while an EPG syncs
        poll: Some(if processing { 3 } else { 10 }),
        select_all: None,
        filters: Vec::new(),
        empty: "No EPGs".to_owned(),
    };
    Ok(Index { table }.render())
}

fn columns() -> Vec<Column> {
    vec![
        Column::text("id", "ID").sortable().toggleable(),
        Column::text("name", "Name").sortable(),
        Column::text("url", "URL").hidden(),
        Column::text("channels_count", "Channels").sortable().toggleable(),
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
            .tooltip("Progress of EPG import/sync"),
        Column::progress("cache_progress", "Cache Progress")
            .sortable()
            .toggleable()
            .tooltip("Progress of EPG cache generation"),
        Column::progress("sd_progress", "SD Progress")
            .sortable()
            .toggleable()
            .tooltip("Progress of SchedulesDirect import (if using)"),
        Column::boolean("is_cached", "Cached").sortable().toggleable(),
        Column::boolean("has_dvr", "Has DVR")
            .toggleable()
            .tooltip("A playlist using this EPG has DVR enabled, so caching also populates DVR programme data"),
        Column::toggle("auto_sync", "Auto Sync", "/epgs/{key}/flags")
            .sortable()
            .toggleable()
            .tooltip("Toggle auto-sync status"),
        Column::text("synced", "Last Synced").sortable().toggleable(),
        Column::text("sync_interval", "Next Sync").sortable().toggleable(),
        Column::text("sync_time", "Sync Time").sortable().toggleable(),
        Column::text("cache_time", "Cache Time").sortable().toggleable(),
        Column::text("created_at", "Created at").sortable().hidden(),
        Column::text("updated_at", "Updated at").sortable().hidden(),
    ]
}

/// An EPG's row, with its uuid for the download links.
async fn row(
    epg: &Epg,
    formatted: &impl Fn(Option<Timestamp>) -> Option<String>,
    format_zoned: &impl Fn(&ZonedDateTime) -> String,
    timezone: &TimeZone,
) -> laravel::Result<(Row, String)> {
    let next_sync = epg
        .auto_sync
        .then(|| crate::support::cron::next_sync(epg.sync_interval.as_deref().unwrap_or_default(), timezone))
        .flatten();
    let mut row = Row::new(epg.id.to_string())
        .cell("id", epg.id)
        .cell("name", epg.name.clone())
        .cell("url", epg.url.clone())
        .cell("channels_count", epg.channels.count())
        .cell("status", status_label(&epg.status))
        .cell("progress", epg.progress)
        .cell("cache_progress", epg.cache_progress)
        .cell("sd_progress", epg.sd_progress)
        .cell("is_cached", epg.is_cached.unwrap_or(false))
        .cell("has_dvr", epg.has_dvr_enabled().await?)
        .cell("auto_sync", epg.auto_sync)
        .cell("synced", formatted(epg.synced))
        .cell(
            "sync_interval",
            next_sync.map_or_else(|| "N/A".to_owned(), |next| format_zoned(&next)),
        )
        .cell("sync_time", sync_time(epg.sync_time.unwrap_or(0.0)))
        .cell("cache_time", sync_time(epg.cache_time.unwrap_or(0.0)))
        .cell("created_at", formatted(epg.created_at))
        .cell("updated_at", formatted(epg.updated_at));

    let schedules_direct = epg.source_type.as_deref() == Some("schedules_direct");
    let mut offered = vec![
        "process",
        "cache",
        "download",
        "mediaflow",
        "reset",
        "delete",
        "edit",
        "view",
    ];
    if epg.is_schedules_direct_disabled() {
        offered.retain(|action| *action != "process");
    }
    if schedules_direct && !epg.is_schedules_direct_disabled() && epg.sd_auth_blocked_code.is_some() {
        offered.push("retry_sd_login");
    }
    row = row.actions(&offered);
    if epg.status == "processing" {
        row = row.disable("process").disable("cache").unselectable();
    }
    Ok((row, epg.uuid.to_string()))
}

/// `PlaylistFacade::mediaFlowProxyEnabled()`: the MediaFlow proxy (`getMediaFlowProxyServerUrl()`)
/// and its password, when one is set.
pub(in crate::http::handlers::ui::epg) fn media_flow_proxy(settings: &GeneralSettings) -> Option<(String, String)> {
    let url = settings.string("mediaflow_proxy_url")?;
    let mut proxy = url.trim_end_matches('/').to_owned();
    if let Some(port) = settings
        .string("mediaflow_proxy_port")
        .filter(|port| !port.is_empty() && port != "0")
    {
        proxy.push(':');
        proxy.push_str(&port);
    }
    Some((proxy, settings.string("mediaflow_proxy_password").unwrap_or_default()))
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
    laravel::abort_if(epg.status == "processing" || epg.is_schedules_direct_disabled(), 403)?;
    actions::process(&epg, fresh_timestamp().await?).await?;
    if from.view() {
        // `ViewEpg`'s
        toast(
            "success",
            "EPG is processing",
            Some(&lang::get!(
                "EPG is being processed in the background. The view will update when complete."
            )),
        )?;
    } else {
        processing_toast()?;
    }
    Ok(Redirect::back())
}

fn processing_toast() -> laravel::Result<()> {
    toast(
        "success",
        "EPG is processing",
        Some(&lang::get!(
            "EPG is being processed in the background. Depending on the size of the guide data, this may take a while. You will be notified on completion."
        )),
    )
}

/// "Process selected": a SchedulesDirect EPG is skipped while SchedulesDirect is off.
pub async fn process_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let now = fresh_timestamp().await?;
    for epg in selected(&user, &input.keys).await? {
        if epg.status != "processing" && !epg.is_schedules_direct_disabled() {
            actions::process(&epg, now).await?;
        }
    }
    toast(
        "success",
        "Selected EPGs are processing",
        Some(&lang::get!(
            "The selected EPGs are being processed in the background. Depending on the size of the guide data, this may take a while."
        )),
    )?;
    Ok(Redirect::back())
}

/// "Generate Cache".
pub async fn cache(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let epg = find(&user, id).await?;
    laravel::abort_if(epg.status == "processing", 403)?;
    actions::cache(&epg, fresh_timestamp().await?).await?;
    toast(
        "success",
        "EPG Cache is being generated",
        Some(&lang::get!(
            "EPG Cache is being generated in the background. You will be notified when complete."
        )),
    )?;
    Ok(Redirect::back())
}

/// "Generate Cache" for the selected EPGs.
pub async fn cache_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let now = fresh_timestamp().await?;
    for epg in selected(&user, &input.keys).await? {
        if epg.status != "processing" {
            actions::cache(&epg, now).await?;
        }
    }
    toast(
        "success",
        "EPG Cache is being generated for selected EPGs",
        Some(&lang::get!(
            "EPG Cache is being generated in the background for the selected EPGs. You will be notified when complete."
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
        Some(&lang::get!("EPG status has been reset.")),
    )?;
    Ok(Redirect::back())
}

/// "Retry SchedulesDirect Login", for an account whose login SchedulesDirect rejected.
pub async fn retry_sd_login(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let epg = find(&user, id).await?;
    laravel::abort_if(
        epg.source_type.as_deref() != Some("schedules_direct")
            || epg.is_schedules_direct_disabled()
            || epg.sd_auth_blocked_code.is_none(),
        403,
    )?;
    actions::retry_sd_login(&epg, fresh_timestamp().await?).await?;
    processing_toast()?;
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

/// The edit page's delete toggle.
#[laravel::input]
#[validate(anyone)]
pub struct DeleteOptions {
    delete_sd_lineup: Option<bool>,
}

/// "Delete", which first takes the EPG's SchedulesDirect lineups off the account when its
/// toggle asks.
pub async fn destroy(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<AfterDelete>,
    Valid(options): Valid<DeleteOptions>,
) -> laravel::Result<Redirect> {
    let epg = find(&user, id).await?;
    if options.delete_sd_lineup == Some(true) {
        form::remove_lineups_before_delete(&epg).await?;
    }
    actions::delete(&epg).await?;
    toast("success", "Deleted", None)?;
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to("/epgs"),
        _ => Redirect::back(),
    })
}

/// "Delete selected": the selected EPGs that aren't processing.
pub async fn destroy_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    for epg in selected(&user, &input.keys).await? {
        if epg.status != "processing" {
            actions::delete(&epg).await?;
        }
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
