//! A scrubber's page (`ViewChannelScrubber`): its details and run logs
//! (`ScrubberLogsRelationManager`), and a run log's page (`ViewChannelScrubberLog`): its
//! summary and the dead channels it found (`DeadChannelsRelationManager`).

use laravel::auth::Authenticated;
use laravel::lang;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use super::{find, method, runtime, status_tone};
use crate::http::handlers::ui::resource::list::{Selected, since, status_label};
use crate::http::handlers::ui::resource::{
    self, Action, Column, Crumb, Detail, Icon, Row, Table, TableQuery, Tone, Variant, toast,
};
use crate::models::{ChannelScrubber, ChannelScrubberLog, ChannelScrubberLogChannel, User};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, php_date_format};

/// The scrubber's page.
#[derive(Page)]
#[page("channel-scrubbers/Show")]
pub struct Show {
    title: String,
    actions: Vec<Action>,
    details: Vec<Detail>,
    table: Table,
}

/// A run log's page.
#[derive(Page)]
#[page("channel-scrubbers/Log")]
pub struct Log {
    title: String,
    breadcrumbs: Vec<Crumb>,
    actions: Vec<Action>,
    details: Vec<Detail>,
    table: Table,
}

/// A log's status color.
fn log_tone(status: &str) -> Tone {
    match status {
        "completed" => Tone::Success,
        "processing" => Tone::Warning,
        "cancelled" => Tone::Gray,
        _ => Tone::Danger,
    }
}

/// A count's badge color: `positive` above zero, else `zero`.
fn count_tone(count: i64, positive: Tone, zero: Tone) -> Tone {
    if count > 0 { positive } else { zero }
}

/// A timestamp as the panel's `DateFormatService` writes it (the column holds the editor's wall
/// clock, which reads back as UTC).
fn date(at: Option<Timestamp>, format: &str) -> Value {
    json!(at.map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), format)))
}

async fn date_format() -> laravel::Result<String> {
    Ok(GeneralSettings::load()
        .await?
        .string("date_format")
        .unwrap_or_else(|| "Y-m-d H:i:s".into()))
}

/// The scrubber's details (the infolist).
async fn details(scrubber: &ChannelScrubber) -> laravel::Result<Vec<Detail>> {
    let now = Timestamp::now();
    let timezone = app_time::timezone(Some(&GeneralSettings::load().await?.timezone_name()));
    let (check_method, method_tone) = method(&scrubber.check_method);
    Ok(vec![
        Detail::text("Name", scrubber.name.clone()),
        Detail::badge("Status", status_label(&scrubber.status), status_tone(&scrubber.status)),
        Detail::badge("Check Method", check_method, method_tone),
        Detail::badge(
            "Last Dead Links",
            scrubber.dead_count.to_string(),
            count_tone(scrubber.dead_count, Tone::Danger, Tone::Success),
        ),
        Detail::text("Last Channels Checked", scrubber.channel_count.to_string()),
        Detail::boolean("Includes VOD", scrubber.include_vod),
        Detail::text(
            "Channels to check",
            if scrubber.scan_failovers {
                lang::get!("Enabled channels and failovers")
            } else if scrubber.scan_all {
                lang::get!("All channels")
            } else {
                lang::get!("Enabled channels")
            },
        ),
        Detail::boolean("Recurring", scrubber.recurring),
        Detail::text("Last Runtime", runtime(scrubber.sync_time)),
        Detail::text(
            "Last Ran",
            scrubber
                .last_run_at
                .map_or_else(|| "-".to_owned(), |at| since(at, now, &timezone)),
        ),
    ])
}

/// The log table's columns, which both pages' tables share.
fn log_columns() -> Vec<Column> {
    vec![
        Column::text("created_at", "Ran At").sortable().toggleable(),
        Column::badge("status", "Status")
            .colors(&[
                ("completed", Tone::Success),
                ("processing", Tone::Warning),
                ("cancelled", Tone::Gray),
                ("*", Tone::Danger),
            ])
            .sortable()
            .toggleable(),
        Column::text("channel_count", "Channels Checked")
            .sortable()
            .toggleable(),
        Column::badge("dead_count", "Dead Links")
            .colors(&[("0", Tone::Success), ("*", Tone::Danger)])
            .sortable()
            .toggleable(),
        Column::badge("disabled_count", "Channels Disabled")
            .colors(&[("0", Tone::Success), ("*", Tone::Warning)])
            .sortable()
            .toggleable(),
        Column::badge("live_count", "Live Channels")
            .colors(&[("0", Tone::Gray), ("*", Tone::Success)])
            .sortable()
            .toggleable(),
        Column::text("runtime", "Runtime").sortable().toggleable(),
    ]
}

const LOG_SORTABLE: &[&str] = &[
    "created_at",
    "status",
    "channel_count",
    "dead_count",
    "disabled_count",
    "live_count",
    "runtime",
];

/// The scrubber's page, with its run logs, newest first.
pub async fn show(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let scrubber = find(&user, id).await?;
    let format = date_format().await?;
    let query = TableQuery {
        sort: query.sort.clone().or_else(|| Some("created_at".to_owned())),
        direction: query.direction.or(Some(resource::Direction::Desc)),
        ..query
    };
    let (logs, sort, pagination) = resource::paginate(
        ChannelScrubberLog::query().filter(ChannelScrubberLog::channel_scrubber_id.eq(scrubber.id)),
        &query,
        &[],
        LOG_SORTABLE,
        "id",
    )
    .await?;
    let base = format!("/channel-scrubbers/{}", scrubber.id);
    let rows = logs
        .into_iter()
        .map(|log| {
            Row::new(log.id.to_string())
                .cell("created_at", date(log.created_at, &format))
                .cell("status", log.status)
                .cell("channel_count", log.channel_count)
                .cell("dead_count", log.dead_count.to_string())
                .cell("disabled_count", log.disabled_count.to_string())
                .cell("live_count", log.live_count.to_string())
                .cell("runtime", runtime(log.runtime))
                .actions(&["delete", "view"])
        })
        .collect();
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: log_columns(),
        rows,
        search: None,
        searchable: false,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![
            Action::delete("delete", "Delete", format!("{base}/channel-scrubber-logs/{{key}}"))
                .icon_only()
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
            Action::visit(
                "view",
                "View log details",
                format!("{base}/channel-scrubber-logs/{{key}}"),
            )
            .icon(Icon::Eye)
            .icon_only(),
        ],
        bulk_actions: vec![
            Action::delete("delete", "Delete selected", format!("{base}/logs")).confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        record_action: Some("view".to_owned()),
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: "No run logs".to_owned(),
    };
    let mut actions = vec![
        Action::visit("back", "Back to Scrubbers", "/channel-scrubbers")
            .icon(Icon::ArrowLeft)
            .variant(Variant::Outline),
    ];
    if scrubber.scan_failovers {
        let mut reset = Action::post(
            "reset_recovery",
            "Reset recovery retries",
            format!("{base}/reset-recovery"),
        )
        .confirm(
            "Reset recovery retries",
            Some("Stop retrying channels kept from failed checks. Enabled channels and failovers are still checked. Use this after retiring streams on purpose."),
            "Reset",
        );
        reset.disabled = scrubber.processing;
        actions.push(reset);
    }
    actions.extend([
        Action::visit("edit", "Edit", format!("{base}/edit")).icon(Icon::Pencil),
        Action::delete("delete", "Delete", format!("{base}?to=index")).confirm(
            "Delete Channel Scrubber",
            Some("Are you sure you would like to do this?"),
            "Delete",
        ),
    ]);
    Ok(Show {
        title: scrubber.name.clone(),
        actions,
        details: details(&scrubber).await?,
        table,
    }
    .render())
}

async fn find_log(scrubber: &ChannelScrubber, id: i64) -> laravel::Result<ChannelScrubberLog> {
    ChannelScrubberLog::query()
        .filter(ChannelScrubberLog::id.eq(id) & ChannelScrubberLog::channel_scrubber_id.eq(scrubber.id))
        .first()
        .await?
        .or_abort(404)
}

/// A run log's page, with the dead channels it found.
pub async fn log(
    Authenticated(user): Authenticated<User>,
    Params((id, log_id)): Params<(i64, i64)>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let scrubber = find(&user, id).await?;
    let log = find_log(&scrubber, log_id).await?;
    let format = date_format().await?;
    let ran_at = date(log.created_at, &format);
    let details = vec![
        Detail::text("Ran At", ran_at.as_str().unwrap_or("-").to_owned()),
        Detail::badge("Status", log.status.clone(), log_tone(&log.status)),
        Detail::text("Runtime", runtime(log.runtime)),
        Detail::text("Channels Checked", log.channel_count.to_string()),
        Detail::badge(
            "Dead Links Found",
            log.dead_count.to_string(),
            count_tone(log.dead_count, Tone::Danger, Tone::Success),
        ),
        Detail::badge(
            "Channels Disabled",
            log.disabled_count.to_string(),
            count_tone(log.disabled_count, Tone::Warning, Tone::Success),
        ),
        Detail::badge(
            "Live Channels",
            log.live_count.to_string(),
            count_tone(log.live_count, Tone::Success, Tone::Gray),
        ),
    ];
    let (channels, sort, pagination) = resource::paginate(
        ChannelScrubberLogChannel::query().filter(ChannelScrubberLogChannel::channel_scrubber_log_id.eq(log.id)),
        &query,
        &["title", "url"],
        &["title"],
        "id",
    )
    .await?;
    let privacy_mode = GeneralSettings::load().await?.bool("privacy_mode", false);
    let url_column = Column::code("url", "URL");
    let rows = channels
        .into_iter()
        .map(|channel| {
            Row::new(channel.id.to_string())
                .cell("title", channel.title)
                .cell("url", channel.url)
                .unselectable()
        })
        .collect();
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("title", "Channel").sortable(),
            // Privacy mode starts it hidden, where the panel blurred its `privacy-sensitive` cells
            if privacy_mode { url_column.hidden() } else { url_column },
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: Vec::new(),
        bulk_actions: Vec::new(),
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: "No dead channels".to_owned(),
    };
    let base = format!("/channel-scrubbers/{}", scrubber.id);
    Ok(Log {
        title: ran_at.as_str().unwrap_or("-").to_owned(),
        breadcrumbs: vec![Crumb::new(scrubber.name.clone(), base.clone())],
        actions: vec![
            Action::visit("back", "Back to Scrubber", base.clone())
                .icon(Icon::ArrowLeft)
                .variant(Variant::Outline),
            Action::delete(
                "delete",
                "Delete",
                format!("{base}/channel-scrubber-logs/{}?to=index", log.id),
            )
            .confirm(
                "Delete Run Log",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        details,
        table,
    }
    .render())
}

async fn delete_logs(scrubber: &ChannelScrubber, ids: Vec<i64>) -> laravel::Result<()> {
    ChannelScrubberLog::query()
        .filter(ChannelScrubberLog::channel_scrubber_id.eq(scrubber.id) & ChannelScrubberLog::id.is_in(ids))
        .delete()
        .await?;
    Ok(())
}

/// A run log deleted, from the scrubber's page or (`?to=index`) its own, which goes back to
/// the scrubber's.
pub async fn destroy_log(
    Authenticated(user): Authenticated<User>,
    Params((id, log_id)): Params<(i64, i64)>,
    Query(after): Query<resource::list::AfterDelete>,
) -> laravel::Result<Redirect> {
    let scrubber = find(&user, id).await?;
    delete_logs(&scrubber, vec![log_id]).await?;
    toast("success", "Deleted", None)?;
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to(format!("/channel-scrubbers/{}", scrubber.id)),
        _ => Redirect::back(),
    })
}

pub async fn destroy_logs(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let scrubber = find(&user, id).await?;
    delete_logs(
        &scrubber,
        input.keys.iter().filter_map(|key| key.parse().ok()).collect(),
    )
    .await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
