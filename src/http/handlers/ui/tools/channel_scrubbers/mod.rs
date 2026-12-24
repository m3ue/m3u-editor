//! Channel Scrubbers (`ChannelScrubberResource`): the user's dead link checks and their last
//! run, with the Recurring switch, Run Now, Cancel, Restart Now and the deletes. The create and
//! edit form is in `form`, and the scrubber's page, with its run logs and their dead channels,
//! in `view`.

mod form;
mod view;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel_rust_wayfinder::Page;

use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp, since, status_label, sync_time};
use crate::http::handlers::ui::resource::{self, Action, Column, Icon, Row, Table, TableQuery, Tone, Variant, toast};
use crate::models::{ChannelScrubber, User};
use crate::playlist::channel_scrubber;
use crate::support::app_time;
use crate::support::settings::GeneralSettings;
use laravel::lang;

/// The scrubbers' pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/channel-scrubbers", index);
    route.post("/channel-scrubbers", form::store);
    route.delete("/channel-scrubbers", destroy_selected);
    route.post("/channel-scrubbers/run", run_selected);
    route.get("/channel-scrubbers/create", form::create);
    route.get("/channel-scrubbers/{record}", view::show);
    route.get("/channel-scrubbers/{record}/edit", form::edit);
    route.put("/channel-scrubbers/{record}", form::update);
    route.put("/channel-scrubbers/{record}/flags", flags);
    route.delete("/channel-scrubbers/{record}", destroy);
    route.post("/channel-scrubbers/{record}/run", run);
    route.post("/channel-scrubbers/{record}/cancel", cancel);
    route.post("/channel-scrubbers/{record}/restart", restart);
    route.post("/channel-scrubbers/{record}/reset-recovery", reset_recovery);
    route.delete("/channel-scrubbers/{record}/logs", view::destroy_logs);
    route.get("/channel-scrubbers/{record}/channel-scrubber-logs/{log}", view::log);
    route.delete(
        "/channel-scrubbers/{record}/channel-scrubber-logs/{log}",
        view::destroy_log,
    );
}

/// `canUseScrubber()`.
pub(in crate::http::handlers::ui) fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.has_permission("use_scrubber"), 403)
}

/// The user's scrubbers (`HasUserFiltering`).
fn owned(user: &User) -> db::Builder<ChannelScrubber> {
    ChannelScrubber::query().filter(ChannelScrubber::user_id.eq(user.id))
}

pub(super) async fn find(user: &User, id: i64) -> laravel::Result<ChannelScrubber> {
    access(user)?;
    owned(user).find(id).await?.or_abort(404)
}

async fn selected(user: &User, keys: &[String]) -> laravel::Result<Vec<ChannelScrubber>> {
    access(user)?;
    let ids: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    owned(user).filter(ChannelScrubber::id.is_in(ids)).get().await
}

/// `Status::getColor()`, by label.
pub(super) const STATUS_TONES: [(&str, Tone); 5] = [
    ("Pending", Tone::Gray),
    ("Processing", Tone::Warning),
    ("Completed", Tone::Success),
    ("Failed", Tone::Danger),
    ("Cancelled", Tone::Gray),
];

pub(super) fn status_tone(status: &str) -> Tone {
    let label = status_label(status);
    STATUS_TONES
        .iter()
        .find(|(name, _)| *name == label)
        .map_or(Tone::Gray, |(_, tone)| *tone)
}

/// The check method as the badge shows it (`strtoupper`), and its color.
pub(super) fn method(check_method: &str) -> (String, Tone) {
    let tone = if check_method == "ffprobe" {
        Tone::Warning
    } else {
        Tone::Info
    };
    (check_method.to_uppercase(), tone)
}

/// A run time as `gmdate('H:i:s')`, `-` when there's none.
pub(super) fn runtime(seconds: Option<f64>) -> String {
    match seconds {
        Some(seconds) if seconds != 0.0 => sync_time(seconds),
        _ => "-".to_owned(),
    }
}

/// The scrubbers.
#[derive(Page)]
#[page("channel-scrubbers/Index")]
pub struct Index {
    table: Table,
}

const SEARCHABLE: &[&str] = &["name"];

const SORTABLE: &[&str] = &[
    "name",
    "status",
    "progress",
    "check_method",
    "channel_count",
    "dead_count",
    "recurring",
    "sync_time",
    "last_run_at",
];

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let (scrubbers, sort, pagination) = resource::paginate(owned(&user), &query, SEARCHABLE, SORTABLE, "id").await?;
    let playlist_ids: Vec<i64> = scrubbers.iter().filter_map(|scrubber| scrubber.playlist_id).collect();
    let playlists = playlist_names(playlist_ids).await?;
    let now = Timestamp::now();
    let timezone = app_time::timezone(Some(&GeneralSettings::load().await?.timezone_name()));
    let mut processing = false;
    let rows = scrubbers
        .into_iter()
        .map(|scrubber| {
            let running = matches!(scrubber.status.as_str(), "processing" | "pending");
            processing |= running;
            let (check_method, _) = method(&scrubber.check_method);
            let offered: &[&str] = if running {
                &["delete", "edit", "view", "cancel", "restart"]
            } else {
                &["delete", "edit", "view", "run"]
            };
            Row::new(scrubber.id.to_string())
                .cell("name", scrubber.name.clone())
                .cell("status", status_label(&scrubber.status))
                .cell("progress", scrubber.progress)
                .cell(
                    "playlist",
                    scrubber
                        .playlist_id
                        .and_then(|id| playlists.get(&id).cloned())
                        .unwrap_or_default(),
                )
                .cell("check_method", check_method)
                .cell("channel_count", scrubber.channel_count)
                .cell("dead_count", scrubber.dead_count.to_string())
                .cell("recurring", scrubber.recurring)
                .cell("sync_time", runtime(scrubber.sync_time))
                .cell("last_run_at", scrubber.last_run_at.map(|at| since(at, now, &timezone)))
                .actions(offered)
        })
        .collect();
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("name", "Name").sortable(),
            Column::badge("status", "Status")
                .sortable()
                .toggleable()
                .colors(&STATUS_TONES),
            Column::progress("progress", "Progress").sortable().toggleable(),
            Column::badge("playlist", "Playlist").toggleable(),
            Column::badge("check_method", "Method")
                .colors(&[("FFPROBE", Tone::Warning), ("*", Tone::Info)])
                .toggleable()
                .sortable(),
            Column::text("channel_count", "Checked")
                .tooltip("Total number of channels checked in the last run.")
                .toggleable()
                .sortable(),
            Column::badge("dead_count", "Dead Links")
                .tooltip("Number of channels with dead links found in the last run.")
                .colors(&[("0", Tone::Success), ("*", Tone::Danger)])
                .toggleable()
                .sortable(),
            Column::toggle("recurring", "Recurring", "/channel-scrubbers/{key}/flags")
                .tooltip("Run automatically after each source sync.")
                .toggleable()
                .sortable(),
            Column::text("sync_time", "Sync Time").toggleable().sortable(),
            Column::text("last_run_at", "Last Ran").sortable().toggleable(),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::visit("create", "New channel scrubber", "/channel-scrubbers/create")
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![
            Action::delete("delete", "Delete", "/channel-scrubbers/{key}")
                .icon_only()
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
            Action::visit("edit", "Edit", "/channel-scrubbers/{key}/edit")
                .icon(Icon::Pencil)
                .icon_only(),
            Action::visit("view", "View scrubber logs", "/channel-scrubbers/{key}")
                .icon(Icon::FileText)
                .icon_only(),
            Action::post("run", "Run Now", "/channel-scrubbers/{key}/run")
                .icon(Icon::Play)
                .icon_only()
                .confirm(
                    "Run Now",
                    Some("Are you sure you want to manually trigger this scrubber to run? This will not modify the \"Recurring\" setting."),
                    "Run Now",
                ),
            Action::post("cancel", "Cancel", "/channel-scrubbers/{key}/cancel")
                .icon(Icon::CircleX)
                .icon_only()
                .variant(Variant::Destructive)
                .confirm(
                    "Cancel",
                    Some("Cancel this scrubber run? The current run will be abandoned. Any channels already disabled during this run will remain disabled."),
                    "Cancel Run",
                ),
            Action::post("restart", "Restart Now", "/channel-scrubbers/{key}/restart")
                .icon(Icon::RefreshCw)
                .icon_only()
                .confirm(
                    "Restart Now",
                    Some("Restart this scrubber? The existing run will be abandoned and a new one will begin."),
                    "Restart Now",
                ),
        ],
        bulk_actions: vec![
            Action::post("run", "Run Now", "/channel-scrubbers/run")
                .icon(Icon::Play)
                .confirm(
                    "Run Now",
                    Some("Run the selected scrubbers now? This will not modify the \"Recurring\" setting."),
                    "Run Now",
                ),
            Action::delete("delete", "Delete selected", "/channel-scrubbers").confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        record_action: None,
        // `RefreshesOnSyncActivity`: quicker while one runs
        poll: Some(if processing { 3 } else { 10 }),
        select_all: None,
        filters: Vec::new(),
        empty: "No channel scrubbers".to_owned(),
    };
    Ok(Index { table }.render())
}

/// Each playlist's name.
pub(super) async fn playlist_names(ids: Vec<i64>) -> laravel::Result<std::collections::HashMap<i64, String>> {
    if ids.is_empty() {
        return Ok(Default::default());
    }
    let rows: Vec<(i64, String)> = db::table("playlists")
        .select(["id", "name"])
        .filter(col("id").is_in(ids))
        .get()
        .await?;
    Ok(rows.into_iter().collect())
}

/// The Recurring switch.
#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    recurring: bool,
}

pub async fn flags(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let scrubber = find(&user, id).await?;
    if scrubber.recurring != input.recurring {
        ChannelScrubber::query()
            .filter(ChannelScrubber::id.eq(scrubber.id))
            .update_values(
                db::Values::new()
                    .set("recurring", input.recurring)
                    .set("updated_at", fresh_timestamp().await?),
            )
            .await?;
    }
    Ok(Redirect::back())
}

/// "Run Now".
pub async fn run(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let scrubber = find(&user, id).await?;
    channel_scrubber::queue_run(&scrubber, false, fresh_timestamp().await?).await?;
    toast(
        "success",
        "Channel scrubber started",
        Some(&lang::get!(
            "The scrubber has been initiated and will run in the background."
        )),
    )?;
    Ok(Redirect::back())
}

/// "Restart Now".
pub async fn restart(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let scrubber = find(&user, id).await?;
    channel_scrubber::queue_run(&scrubber, true, fresh_timestamp().await?).await?;
    toast(
        "success",
        "Channel scrubber restarted",
        Some(&lang::get!("The scrubber has been re-initiated.")),
    )?;
    Ok(Redirect::back())
}

/// "Cancel".
pub async fn cancel(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let scrubber = find(&user, id).await?;
    channel_scrubber::cancel(&scrubber, fresh_timestamp().await?).await?;
    toast(
        "warning",
        "Scrubber run cancelled",
        Some(&lang::get!(
            "The run has been cancelled. In-progress checks will complete before stopping."
        )),
    )?;
    Ok(Redirect::back())
}

/// "Reset recovery retries", which waits for a run to finish (it would change the channels the
/// run is checking).
pub async fn reset_recovery(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<Redirect> {
    let scrubber = find(&user, id).await?;
    if scrubber.processing {
        toast(
            "warning",
            "Scrubber is running",
            Some(&lang::get!(
                "Recovery retries can be reset once the current run finishes."
            )),
        )?;
        return Ok(Redirect::back());
    }
    channel_scrubber::reset_recovery(&scrubber, fresh_timestamp().await?).await?;
    toast(
        "success",
        "Recovery retries reset",
        Some(&lang::get!(
            "Channels kept from failed checks will no longer be retried."
        )),
    )?;
    Ok(Redirect::back())
}

/// "Run Now" for the selected scrubbers.
pub async fn run_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let now = fresh_timestamp().await?;
    for scrubber in selected(&user, &input.keys).await? {
        channel_scrubber::queue_run(&scrubber, false, now).await?;
    }
    toast(
        "success",
        "Channel scrubbers started",
        Some(&lang::get!("The selected scrubbers have been initiated.")),
    )?;
    Ok(Redirect::back())
}

/// The scrubbers deleted, with their logs and dead channels (the tables' cascades).
async fn delete(ids: Vec<i64>) -> laravel::Result<()> {
    ChannelScrubber::query()
        .filter(ChannelScrubber::id.is_in(ids))
        .delete()
        .await?;
    Ok(())
}

pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<resource::list::AfterDelete>,
) -> laravel::Result<Redirect> {
    let scrubber = find(&user, id).await?;
    delete(vec![scrubber.id]).await?;
    toast("success", "Deleted", None)?;
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to("/channel-scrubbers"),
        _ => Redirect::back(),
    })
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let ids = selected(&user, &input.keys)
        .await?
        .into_iter()
        .map(|scrubber| scrubber.id)
        .collect();
    delete(ids).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
