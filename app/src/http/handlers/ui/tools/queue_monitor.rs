//! Job Monitor (`QueueMonitorResource`, admins only): the job attempts
//! `crate::listeners::queue_monitor` records, with the stats widget (`QueueStatsOverview`), the
//! All, Running, Succeeded and Failed tabs, the queue filter, Retry and the deletes, and Clear
//! History. The worker records an attempt once it ends, so the Running tab lists the jobs
//! Horizon has reserved now instead.

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp, since};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Icon, Listing, Row, SortKey, Stat, Table, TableFilter, TableTab, Tone, Variant, toast,
};
use crate::models::{QueueMonitor, User};
use crate::support::lang;
use crate::support::numbers::number_format;
use crate::support::settings::GeneralSettings;

pub(super) fn routes(route: &mut Router) {
    route.get("/queue-monitor/queue-monitors", index);
    route.get("/queue-monitor/indicator", indicator);
    route.delete("/queue-monitor/queue-monitors/history", clear_history);
    route.post("/queue-monitor/queue-monitors/retry", retry_selected);
    route.post("/queue-monitor/queue-monitors/reset-queue", reset_queue);
    route.delete("/queue-monitor/queue-monitors", destroy_selected);
    route.post("/queue-monitor/queue-monitors/{record}/retry", retry);
    route.delete("/queue-monitor/queue-monitors/{record}", destroy);
}

const PATH: &str = "/queue-monitor/queue-monitors";

/// The most of Horizon's pending jobs read for the reserved ones (fifty a page).
const HORIZON_PAGES: i64 = 20;

#[derive(Page)]
#[page("queue-monitor/Index")]
pub struct Index {
    stats: Vec<Stat>,
    table: Table,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct MonitorQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    #[serde(rename = "activeTab")]
    active_tab: Option<String>,
    queue: Option<String>,
}

/// The selected rows' ids.
fn selected_ids(selected: &Selected) -> Vec<i64> {
    selected.keys.iter().filter_map(|key| key.parse().ok()).collect()
}

fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.is_admin, 403)
}

/// A job Horizon has reserved: one running now.
#[derive(Clone, Debug)]
struct RunningJob {
    id: String,
    name: String,
    queue: String,
    attempt: i64,
    reserved_at: Option<Timestamp>,
}

/// The jobs Horizon has reserved, oldest first; none when Horizon's store can't be read.
async fn running_jobs() -> Vec<RunningJob> {
    horizon_jobs().await.map(|(running, _)| running).unwrap_or_default()
}

/// Horizon's pending jobs: those reserved (running, oldest first) and those still waiting; none
/// when its store can't be read.
async fn horizon_jobs() -> Option<(Vec<RunningJob>, Vec<RunningJob>)> {
    let jobs = laravel_horizon::repositories::jobs::JobRepository::current().ok()?;
    let mut running = Vec::new();
    let mut waiting = Vec::new();
    let mut after = None;
    for _ in 0..HORIZON_PAGES {
        let records = match jobs.get_by_type("pending_jobs", after).await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(%error, "couldn't read Horizon's pending jobs");
                // Unreadable from the start, Horizon's store is down; later, what was read stands
                after?;
                break;
            }
        };
        let Some(last) = records.last() else {
            break;
        };
        after = last.get("index").and_then(Value::as_i64);
        for record in &records {
            let text = |key: &str| record.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
            let payload: Value = serde_json::from_str(&text("payload")).unwrap_or_default();
            let job = RunningJob {
                id: text("id"),
                name: text("name"),
                queue: text("queue"),
                attempt: payload.get("attempts").and_then(Value::as_i64).unwrap_or(0) + 1,
                reserved_at: text("reserved_at")
                    .parse::<f64>()
                    .ok()
                    .and_then(|seconds| Timestamp::from_second(seconds as i64).ok()),
            };
            if text("status") == "reserved" {
                running.push(job);
            } else {
                waiting.push(job);
            }
        }
        if records.len() < 50 {
            break;
        }
    }
    running.sort_by_key(|job| job.reserved_at);
    Some((running, waiting))
}

/// A job in the queue indicator (`QueueIndicatorService::normalizeJobs()`).
#[derive(serde::Serialize, serde::Deserialize)]
struct IndicatorJob {
    id: String,
    name: String,
    human_name: String,
    queue: String,
}

/// The queue indicator's snapshot (`QueueIndicatorService::getSnapshot()`). The worker runs no
/// job batches, so there are none to list.
#[derive(serde::Serialize, serde::Deserialize)]
struct Snapshot {
    running: usize,
    queued: u64,
    running_jobs: Vec<IndicatorJob>,
    upcoming: Vec<IndicatorJob>,
    degraded: bool,
}

/// The most jobs of each kind the indicator lists.
const INDICATOR_LIMIT: usize = 10;

async fn snapshot() -> Snapshot {
    let Some((running, waiting)) = horizon_jobs().await else {
        return Snapshot {
            running: 0,
            queued: 0,
            running_jobs: Vec::new(),
            upcoming: Vec::new(),
            degraded: true,
        };
    };
    let listed = |jobs: &[RunningJob]| {
        jobs.iter()
            .take(INDICATOR_LIMIT)
            .map(|job| IndicatorJob {
                id: job.id.clone(),
                name: job.name.clone(),
                human_name: headline(&job.name),
                queue: job.queue.clone(),
            })
            .collect()
    };
    // `resolveQueuedCount()`: the queues' lengths, else the waiting jobs counted
    let lengths: u64 = laravel_horizon::repositories::workload::workload()
        .await
        .unwrap_or_default()
        .iter()
        .filter_map(|queue| queue.get("length").and_then(Value::as_u64))
        .sum();
    Snapshot {
        running: running.len(),
        queued: if lengths > 0 { lengths } else { waiting.len() as u64 },
        running_jobs: listed(&running),
        upcoming: listed(&waiting),
        degraded: false,
    }
}

/// The header's queue indicator (`QueueIndicatorController`, admins only, as only they see it),
/// kept five seconds.
async fn indicator(Authenticated(user): Authenticated<User>) -> laravel::Result<Json<Snapshot>> {
    access(&user)?;
    let snapshot = laravel::cache::remember(
        "queue-indicator-snapshot",
        laravel::time::SignedDuration::from_secs(5),
        async || Ok(snapshot().await),
    )
    .await?;
    Ok(Json(snapshot))
}

/// `Str::headline(class_basename($name))`: a job's name as words.
fn headline(name: &str) -> String {
    let base = name.rsplit('\\').next().unwrap_or(name);
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut previous_lower = false;
    for character in base.chars() {
        if !character.is_alphanumeric() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            previous_lower = false;
            continue;
        }
        if character.is_uppercase() && previous_lower && !word.is_empty() {
            words.push(std::mem::take(&mut word));
        }
        previous_lower = character.is_lowercase() || character.is_ascii_digit();
        word.push(character);
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
        .into_iter()
        .map(|word| {
            let mut characters = word.chars();
            characters
                .next()
                .map_or_else(String::new, |first| first.to_uppercase().chain(characters).collect())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The Duration column: milliseconds, seconds, or minutes and seconds.
fn duration_label(milliseconds: Option<i64>) -> String {
    let Some(milliseconds) = milliseconds else {
        return "-".to_owned();
    };
    if milliseconds < 1000 {
        return format!("{milliseconds}ms");
    }
    let seconds = milliseconds / 1000;
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let (minutes, remaining) = (seconds / 60, seconds % 60);
    if remaining > 0 {
        format!("{minutes}m {remaining}s")
    } else {
        format!("{minutes}m")
    }
}

/// `formatDuration()`: the average as seconds, or minutes and seconds.
fn average_label(seconds: i64) -> String {
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let (minutes, remaining) = (seconds / 60, seconds % 60);
    if remaining > 0 {
        format!("{minutes}m {remaining}s")
    } else {
        format!("{minutes}m")
    }
}

fn status_label(status: &str) -> String {
    let mut characters = status.chars();
    let title: String = characters
        .next()
        .map_or_else(String::new, |first| first.to_uppercase().chain(characters).collect());
    lang::get(&title)
}

/// The stats widget: running now, then the recorded attempts' outcomes and average length.
async fn stats(running: usize) -> laravel::Result<Vec<Stat>> {
    let finished = || QueueMonitor::query().filter(QueueMonitor::finished_at.is_not_null());
    let succeeded = finished().filter(QueueMonitor::failed.eq(false)).count().await?;
    let failed = finished().filter(QueueMonitor::failed.eq(true)).count().await?;
    // An average over a timestamp difference, which the builder has no form for
    let average: Option<f64> = db::default_connection()?
        .query(
            "select coalesce(avg(extract(epoch from (finished_at - started_at))), 0)::float8 \
             from queue_monitor where finished_at is not null",
        )
        .scalar::<f64>()
        .await?;
    let average = average.unwrap_or(0.0).round() as i64;
    Ok(vec![
        Stat {
            label: lang::get("Running"),
            value: running.to_string(),
            description: lang::get("Jobs currently processing"),
            icon: Icon::RefreshCw,
        },
        Stat {
            label: lang::get("Succeeded"),
            value: number_format(succeeded as f64, 0),
            description: lang::get("Last 7 days"),
            icon: Icon::CircleCheck,
        },
        Stat {
            label: lang::get("Failed"),
            value: number_format(failed as f64, 0),
            description: lang::get("Last 7 days"),
            icon: Icon::CircleX,
        },
        Stat {
            label: lang::get("Avg. Duration"),
            value: average_label(average),
            description: lang::get("Per completed job"),
            icon: Icon::Clock,
        },
    ])
}

/// A recorded attempt's row.
fn monitor_row(monitor: &QueueMonitor, now: Timestamp, timezone: &TimeZone) -> Row {
    let name = monitor.name.clone().unwrap_or_default();
    let mut row = Row::new(monitor.id.to_string())
        .cell("status", status_label(monitor.status()))
        .cell(
            "name",
            if name.is_empty() {
                "-".to_owned()
            } else {
                headline(&name)
            },
        )
        .cell("queue", json!(monitor.queue))
        .cell("attempt", monitor.attempt)
        .cell("progress", monitor.progress)
        .cell("duration_ms", duration_label(monitor.duration_ms()))
        .cell(
            "started_at",
            json!(monitor.started_at.map(|at| since(at, now, timezone))),
        )
        .cell(
            "exception_message",
            json!(monitor.exception_message.as_deref().map(|message| {
                if message.chars().count() > 60 {
                    format!("{}...", message.chars().take(60).collect::<String>())
                } else {
                    message.to_owned()
                }
            })),
        )
        .tooltip("name", name)
        .actions(&if monitor.failed {
            vec!["retry", "delete"]
        } else {
            vec!["delete"]
        });
    if let Some(batch) = &monitor.batch_name {
        row = row.description("name", lang::trans("Batch: :name", &[("name", batch)]));
    }
    if let Some(message) = &monitor.exception_message {
        row = row.tooltip("exception_message", message.clone());
    }
    row
}

/// A running job's row, from Horizon.
fn running_row(job: &RunningJob, now: Timestamp) -> Row {
    Row::new(job.id.clone())
        .cell("status", status_label("running"))
        .cell("name", headline(&job.name))
        .cell("queue", job.queue.clone())
        .cell("attempt", job.attempt)
        .cell("progress", 0)
        .cell("duration_ms", "-")
        .cell(
            "started_at",
            json!(
                job.reserved_at
                    .map(|at| format!("{} ago", crate::support::carbon::diff_for_humans(at, now)))
            ),
        )
        .cell("exception_message", Value::Null)
        .tooltip("name", job.name.clone())
        .unselectable()
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<MonitorQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let timezone = GeneralSettings::load().await?.timezone();
    let now = Timestamp::now();
    let running = running_jobs().await;
    let queues: Vec<String> = QueueMonitor::query()
        .filter(QueueMonitor::queue.is_not_null())
        .distinct()
        .pluck(QueueMonitor::queue)
        .await?
        .into_iter()
        .flatten()
        .collect();
    let filters = vec![TableFilter::new(
        "queue",
        "Queue",
        queues.iter().map(|queue| Choice::new(queue, queue)).collect(),
        query.queue.clone().filter(|queue| queues.contains(queue)),
    )];
    let queue = filters[0].value.clone();
    let scoped = || {
        let builder = QueueMonitor::query();
        match &queue {
            Some(queue) => builder.filter(QueueMonitor::queue.eq(queue.clone())),
            None => builder,
        }
    };
    let succeeded = || {
        scoped()
            .filter(QueueMonitor::finished_at.is_not_null())
            .filter(QueueMonitor::failed.eq(false))
    };
    let failed = || scoped().filter(QueueMonitor::failed.eq(true));
    let running: Vec<RunningJob> = running
        .into_iter()
        .filter(|job| queue.as_ref().is_none_or(|queue| job.queue == *queue))
        .collect();
    let tabs = vec![
        TableTab::new("all", "All", None, Some(scoped().count().await? as i64)),
        TableTab::new("running", "Running", None, Some(running.len() as i64)),
        TableTab::new("succeeded", "Succeeded", None, Some(succeeded().count().await? as i64)),
        TableTab::new("failed", "Failed", None, Some(failed().count().await? as i64)),
    ];
    let active = query
        .active_tab
        .clone()
        .filter(|tab| tabs.iter().any(|candidate| candidate.name == *tab))
        .unwrap_or_else(|| "all".to_owned());
    let table_query = resource::TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone().or_else(|| Some("started_at".to_owned())),
        direction: query.direction.or(Some(resource::Direction::Desc)),
        page: query.page,
    };
    let sortable = ["queue", "attempt", "progress", "started_at"];
    let (rows, sort, pagination) = if active == "running" {
        let (jobs, sort, pagination) = Listing {
            items: running.clone(),
            searchable: |job: &RunningJob| job.name.clone(),
            sort_key: |job: &RunningJob, column: &str| match column {
                "queue" => Some(SortKey::Text(job.queue.clone())),
                "attempt" => Some(SortKey::Number(job.attempt as f64)),
                "started_at" => job.reserved_at.map(|at| SortKey::Number(at.as_second() as f64)),
                _ => None,
            },
        }
        .query(&table_query, &sortable);
        (jobs.iter().map(|job| running_row(job, now)).collect(), sort, pagination)
    } else {
        let builder = match active.as_str() {
            "succeeded" => succeeded(),
            "failed" => failed(),
            _ => scoped(),
        };
        let (monitors, sort, pagination) =
            resource::paginate(builder, &table_query, &["name"], &sortable, "id").await?;
        let rows: Vec<Row> = monitors
            .iter()
            .map(|monitor| monitor_row(monitor, now, &timezone))
            .collect();
        (rows, sort, pagination)
    };

    let (running_status, succeeded_status, failed_status) = (
        status_label("running"),
        status_label("succeeded"),
        status_label("failed"),
    );
    let table = Table {
        columns: vec![
            Column::badge("status", "Status").colors(&[
                (running_status.as_str(), Tone::Primary),
                (succeeded_status.as_str(), Tone::Success),
                (failed_status.as_str(), Tone::Danger),
            ]),
            Column::text("name", "Job"),
            Column::badge("queue", "Queue").sortable(),
            Column::text("attempt", "Attempt").sortable(),
            Column::progress("progress", "Progress").sortable(),
            Column::text("duration_ms", "Duration"),
            Column::text("started_at", "Started").sortable().toggleable(),
            Column::text("exception_message", "Error").toggleable().hidden(),
        ],
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::group(
                "actions",
                "Actions",
                vec![
                    Action::delete("clear_history", "Clear History", format!("{PATH}/history"))
                        .variant(Variant::Default)
                        .confirm(
                            "Clear Job History",
                            Some("This will permanently delete all recorded job history. Running jobs will not be affected."),
                            "Clear history",
                        ),
                    reset_queue_action(format!("{PATH}/reset-queue")),
                ],
            )
            .variant(Variant::Outline),
        ],
        row_actions: vec![
            Action::post("retry", "Retry", format!("{PATH}/{{key}}/retry"))
                .icon(Icon::RefreshCw)
                .icon_only(),
            Action::delete("delete", "Delete", format!("{PATH}/{{key}}"))
                .icon_only()
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
        ],
        bulk_actions: if active == "running" {
            Vec::new()
        } else {
            vec![
                Action::post("retry_failed", "Retry Failed", format!("{PATH}/retry")).icon(Icon::RefreshCw),
                Action::delete("delete", "Delete selected", PATH).confirm(
                    "Delete selected",
                    Some("Are you sure you would like to do this?"),
                    "Delete",
                ),
            ]
        },
        empty: lang::get("No jobs recorded yet"),
        record_action: Some(String::new()),
        poll: Some(10),
        filters,
        tabs,
        active_tab: Some(active),
    };
    Ok(Index {
        stats: stats(running.len()).await?,
        table,
    }
    .render())
}

/// Requeues failed jobs still in the failed jobs table through `queue:retry`, as the panel's
/// `Artisan::call()` did; how many it queued.
async fn retry_jobs(job_ids: Vec<String>) -> laravel::Result<usize> {
    let available: Vec<String> = db::table("rust_failed_jobs")
        .filter(col("job_id").is_in(job_ids))
        .pluck("job_id")
        .await?;
    if available.is_empty() {
        return Ok(0);
    }
    let binary = std::env::current_exe()?;
    let mut command = vec![binary.to_string_lossy().into_owned(), "queue:retry".to_owned()];
    command.extend(available.iter().cloned());
    laravel::process::run(command).await?.ensure_successful()?;
    Ok(available.len())
}

/// Reset Queue: the confirmation the Job Monitor and Settings > Sync Options share.
pub(in crate::http::handlers::ui) fn reset_queue_action(url: String) -> Action {
    Action::post("reset_queue", "Reset Queue", url)
        .icon(Icon::TriangleAlert)
        .variant(Variant::Destructive)
        .confirm(
            "Reset Queue",
            Some("Resetting the queue will restart the queue workers and flush any pending jobs. Any syncs or background processes will be stopped and removed. Only perform this action if you are having sync issues."),
            "I understand, reset now",
        )
}

pub async fn reset_queue(Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    access(&user)?;
    crate::support::restart_queue::reset(fresh_timestamp().await?).await?;
    toast(
        "success",
        "Queue reset",
        Some("The queue workers have been restarted and any pending jobs flushed."),
    )?;
    Ok(Redirect::back())
}

pub async fn retry(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    access(&user)?;
    let monitor = QueueMonitor::find(id).await?.or_abort(404)?;
    if retry_jobs(vec![monitor.job_id]).await? == 0 {
        toast("warning", "Failed job is no longer available to retry", None)?;
    } else {
        toast("success", "Job queued for retry", None)?;
    }
    Ok(Redirect::back())
}

pub async fn retry_selected(
    Authenticated(user): Authenticated<User>,
    Valid(selected): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let job_ids: Vec<String> = QueueMonitor::query()
        .filter(QueueMonitor::id.is_in(selected_ids(&selected)))
        .filter(QueueMonitor::failed.eq(true))
        .pluck(QueueMonitor::job_id)
        .await?;
    if retry_jobs(job_ids).await? == 0 {
        toast("warning", "No failed jobs are available to retry", None)?;
    } else {
        toast("success", "Failed jobs queued for retry", None)?;
    }
    Ok(Redirect::back())
}

pub async fn destroy(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    access(&user)?;
    QueueMonitor::find(id).await?.or_abort(404)?.delete().await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(selected): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    QueueMonitor::query()
        .filter(QueueMonitor::id.is_in(selected_ids(&selected)))
        .delete()
        .await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// "Clear History": every finished attempt deleted.
pub async fn clear_history(Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    access(&user)?;
    QueueMonitor::query()
        .filter(QueueMonitor::finished_at.is_not_null())
        .delete()
        .await?;
    toast("success", "Job history cleared", None)?;
    Ok(Redirect::back())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_durations_read_as_the_panel_showed_them() {
        assert_eq!(headline("App\\Jobs\\ProcessM3uImport"), "Process M3u Import");
        assert_eq!(
            headline("system.delete-postgres-rollback-copies"),
            "System Delete Postgres Rollback Copies"
        );
        assert_eq!(duration_label(None), "-");
        assert_eq!(duration_label(Some(450)), "450ms");
        assert_eq!(duration_label(Some(42_000)), "42s");
        assert_eq!(duration_label(Some(120_000)), "2m");
        assert_eq!(duration_label(Some(125_500)), "2m 5s");
        assert_eq!(average_label(0), "0s");
        assert_eq!(average_label(3_725), "62m 5s");
    }
}
