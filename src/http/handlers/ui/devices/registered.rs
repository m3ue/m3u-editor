//! Registered Devices (`TvDeviceResource`, admin only): every M3U TV install that paired with a
//! playlist, with its owner, platform, app version and push registration, Log out, Revoke and
//! Restore access (`crate::tv_devices`), the deletes, and the diagnostic logs it uploaded (a
//! page here, the panel's slide-over).

use std::collections::{HashMap, HashSet};

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::json;

use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp, since};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Icon, Row, Table, TableFilter, Tone, Variant, toast,
};
use crate::models::{TvDevice, User};
use crate::playlist::output::Kind;
use crate::support::settings::GeneralSettings;
use crate::support::{lang, numbers, php_date_format};

/// The registry's pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/devices/registered", index);
    route.delete("/devices/registered", destroy_selected);
    route.post("/devices/registered/logout", logout_selected);
    route.post("/devices/registered/revoke", revoke_selected);
    route.post("/devices/registered/restore", restore_selected);
    route.delete("/devices/registered/{record}", destroy);
    route.post("/devices/registered/{record}/logout", logout);
    route.post("/devices/registered/{record}/revoke", revoke);
    route.post("/devices/registered/{record}/restore", restore);
    route.get("/devices/registered/{record}/logs", logs);
    route.get("/devices/registered/{record}/logs/{log}/download", download);
}

/// A device, with what the table shows of it.
#[laravel::model::model(table = "tv_devices")]
struct Device {
    id: i64,
    device_id: String,
    notifiable_type: Option<String>,
    notifiable_id: Option<i64>,
    device_name: Option<String>,
    platform: Option<String>,
    app_version: Option<String>,
    last_seen_at: Option<Timestamp>,
    revoked_at: Option<Timestamp>,
    created_at: Option<Timestamp>,
}

impl Device {
    fn supports_remote_deregister(&self) -> bool {
        self.app_version.as_deref().is_some_and(|version| {
            crate::support::php_version::version_compare(version, TvDevice::MIN_DEREGISTER_VERSION).is_ge()
        })
    }
}

/// `canAccess()`: admins, while the push relay is on.
pub(in crate::http::handlers::ui) async fn access(user: &User) -> laravel::Result<GeneralSettings> {
    laravel::abort_if(!user.is_admin, 403)?;
    let settings = GeneralSettings::load().await?;
    laravel::abort_if(!super::push_relay_enabled(&settings), 403)?;
    Ok(settings)
}

const PLATFORMS: [(&str, &str); 7] = [
    ("android", "Android"),
    ("androidtv", "Android TV"),
    ("ios", "iOS"),
    ("tvos", "tvOS"),
    ("macos", "macOS"),
    ("windows", "Windows"),
    ("linux", "Linux"),
];

/// The platform column's `formatStateUsing()`.
fn platform_label(platform: Option<&str>) -> String {
    match platform {
        None | Some("") => lang::get("Unknown"),
        Some(platform) => PLATFORMS
            .iter()
            .find(|(value, _)| *value == platform && !matches!(*value, "android" | "windows" | "linux"))
            .map(|(_, label)| (*label).to_owned())
            // `ucfirst()`
            .unwrap_or_else(|| {
                let mut chars = platform.chars();
                chars
                    .next()
                    .map(|first| first.to_uppercase().chain(chars).collect())
                    .unwrap_or_default()
            }),
    }
}

/// The platform column's `color()`.
fn platform_tone(platform: Option<&str>) -> Tone {
    match platform {
        Some("android" | "androidtv") => Tone::Success,
        Some("windows") => Tone::Info,
        _ => Tone::Gray,
    }
}

/// The page.
#[derive(Page)]
#[page("devices/Registered")]
pub struct Registered {
    table: Table,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct DevicesQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    platform: Option<String>,
    revoked: Option<String>,
    stale: Option<String>,
}

const SORTABLE: &[&str] = &["device_name", "platform", "last_seen_at", "created_at"];

/// The `(morph, id)`s of the playlists whose name, or owner's name, holds `search` (the
/// Playlist and Owner columns' searches).
async fn matching_playlists(search: &str) -> laravel::Result<Vec<(Kind, Vec<i64>)>> {
    let owners: Vec<i64> = db::table("users")
        .filter(col("name").contains(search))
        .pluck("id")
        .await?;
    let mut found = Vec::new();
    for kind in [Kind::Standard, Kind::Custom, Kind::Merged, Kind::Alias] {
        let mut matches = col("name").contains(search);
        if !owners.is_empty() {
            matches |= col("user_id").is_in(owners.clone());
        }
        let ids: Vec<i64> = db::table(kind.table()).filter(matches).pluck("id").await?;
        if !ids.is_empty() {
            found.push((kind, ids));
        }
    }
    Ok(found)
}

/// Each device's playlist name and owner name.
async fn owners(devices: &[Device]) -> laravel::Result<HashMap<(String, i64), (String, Option<String>)>> {
    let mut found = HashMap::new();
    let mut user_ids = HashSet::new();
    let mut playlists = Vec::new();
    for kind in [Kind::Standard, Kind::Custom, Kind::Merged, Kind::Alias] {
        let ids: Vec<i64> = devices
            .iter()
            .filter(|device| device.notifiable_type.as_deref().and_then(Kind::from_morph) == Some(kind))
            .filter_map(|device| device.notifiable_id)
            .collect();
        if ids.is_empty() {
            continue;
        }
        let rows: Vec<(i64, String, i64)> = db::table(kind.table())
            .select(["id", "name", "user_id"])
            .filter(col("id").is_in(ids))
            .get()
            .await?;
        for (id, name, user_id) in rows {
            user_ids.insert(user_id);
            playlists.push((kind.morph().to_owned(), id, name, user_id));
        }
    }
    let users: HashMap<i64, String> = if user_ids.is_empty() {
        HashMap::new()
    } else {
        db::table("users")
            .select(["id", "name"])
            .filter(col("id").is_in(user_ids.into_iter().collect::<Vec<_>>()))
            .get::<(i64, String)>()
            .await?
            .into_iter()
            .collect()
    };
    for (morph, id, name, user_id) in playlists {
        found.insert((morph, id), (name, users.get(&user_id).cloned()));
    }
    Ok(found)
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<DevicesQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let settings = access(&user).await?;
    let timezone = settings.timezone();
    let stale_days = crate::config::editor().push_relay_stale_days();
    let now = Timestamp::now();
    // The columns hold the editor's wall clock
    let stale_before = crate::support::app_time::wall_clock(now, &timezone).as_second() - stale_days * 86_400;
    let stale_before = Timestamp::from_second(stale_before).unwrap_or(now);

    let filters = vec![
        TableFilter::new(
            "platform",
            "Platform",
            PLATFORMS
                .iter()
                .map(|(value, label)| Choice::new(value, label))
                .collect(),
            query.platform.clone(),
        ),
        TableFilter::new(
            "revoked",
            "Revoked",
            vec![Choice::new("1", &lang::get("Revoked"))],
            query.revoked.clone(),
        ),
        TableFilter::new(
            "stale",
            "Stale (past prune window)",
            vec![Choice::new("1", &lang::get("Stale (past prune window)"))],
            query.stale.clone(),
        ),
    ];
    let mut builder = Device::query();
    if let Some(platform) = filters[0].value.clone() {
        builder = builder.filter(Device::platform.eq(platform));
    }
    if filters[1].value.is_some() {
        builder = builder.filter(col("revoked_at").is_not_null());
    }
    if filters[2].value.is_some() {
        builder = builder.filter(col("last_seen_at").lt(stale_before));
    }
    // Name, Owner and Playlist are searched (the owner's and playlist's through `notifiable`)
    let search = query.search.clone().filter(|search| !search.trim().is_empty());
    if let Some(search) = search.as_deref() {
        let mut terms = vec![col("device_name").contains(search)];
        for (kind, ids) in matching_playlists(search).await? {
            terms.push(col("notifiable_type").eq(kind.morph()) & col("notifiable_id").is_in(ids));
        }
        builder = builder.filter(db::any(terms));
    }
    let table_query = resource::TableQuery {
        search: None,
        sort: query.sort.clone().or_else(|| Some("last_seen_at".to_owned())),
        direction: query.direction.or(Some(resource::Direction::Desc)),
        page: query.page,
    };
    let (devices, sort, pagination) = resource::paginate(builder, &table_query, &[], SORTABLE, "id").await?;
    let ids: Vec<i64> = devices.iter().map(|device| device.id).collect();
    let log_counts: HashMap<i64, i64> = if ids.is_empty() {
        HashMap::new()
    } else {
        db::table("tv_device_logs")
            .select([col("tv_device_id").into(), db::raw!("COUNT(*)").alias("count")] as [db::Selection; 2])
            .filter(col("tv_device_id").is_in(ids))
            .group_by(["tv_device_id"])
            .get::<(i64, i64)>()
            .await?
            .into_iter()
            .collect()
    };
    let device_ids: Vec<String> = devices.iter().map(|device| device.device_id.clone()).collect();
    let pushing: HashSet<String> = if device_ids.is_empty() {
        HashSet::new()
    } else {
        db::table("push_device_tokens")
            .filter(col("device_id").is_in(device_ids))
            .pluck::<String>("device_id")
            .await?
            .into_iter()
            .collect()
    };
    let owners = owners(&devices).await?;
    let unknown_device = lang::get("Unknown device");

    let rows = devices
        .into_iter()
        .map(|device| {
            let revoked = device.revoked_at.is_some();
            let supported = device.supports_remote_deregister();
            let logs = log_counts.get(&device.id).copied().unwrap_or(0);
            let owner = device
                .notifiable_type
                .clone()
                .zip(device.notifiable_id)
                .and_then(|key| owners.get(&key).cloned());
            let mut actions = vec!["logs", "delete", "logout"];
            actions.push(if revoked { "restore" } else { "revoke" });
            let mut row = Row::new(device.id.to_string())
                .cell("device_name", json!(device.device_name))
                .placeholder("device_name", unknown_device.clone())
                .cell("owner", json!(owner.as_ref().and_then(|(_, owner)| owner.clone())))
                .cell("playlist", json!(owner.as_ref().map(|(name, _)| name.clone())))
                .cell("platform", platform_label(device.platform.as_deref()))
                .cell("app_version", json!(device.app_version))
                .placeholder("app_version", lang::get("Unknown"))
                .cell(
                    "push",
                    if pushing.contains(&device.device_id) {
                        "yes"
                    } else {
                        "no"
                    },
                )
                .cell(
                    "last_seen_at",
                    json!(device.last_seen_at.map(|at| since(at, now, &timezone))),
                )
                .cell(
                    "created_at",
                    json!(device.created_at.map(|at| since(at, now, &timezone))),
                )
                .actions(&actions);
            if revoked {
                row = row.description("device_name", lang::get("Revoked"));
            }
            if logs == 0 {
                row = row.disable("logs").tooltip(
                    "device_name",
                    lang::get(
                        "No logs uploaded. Upload them from Settings > General > Logs & Diagnostics in the M3U TV app.",
                    ),
                );
            }
            if revoked || !supported {
                row = row.disable("logout");
            }
            if !supported {
                row = row.disable("revoke");
            }
            if device
                .last_seen_at
                .is_some_and(|at| at.as_second() < stale_before.as_second())
            {
                row = row.tooltip("last_seen_at", lang::get("Stale (past prune window)"));
            }
            row
        })
        .collect();

    let platform_colors: Vec<(String, Tone)> = PLATFORMS
        .iter()
        .map(|(value, _)| (platform_label(Some(value)), platform_tone(Some(value))))
        .collect();
    let platform_colors: Vec<(&str, Tone)> = platform_colors
        .iter()
        .map(|(label, tone)| (label.as_str(), *tone))
        .chain([("*", Tone::Gray)])
        .collect();
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("device_name", "Name").sortable(),
            Column::text("owner", "Owner"),
            Column::text("playlist", "Playlist"),
            Column::badge("platform", "Platform").colors(&platform_colors).sortable(),
            Column::badge("app_version", "App version").toggleable(),
            Column::icon(
                "push",
                "Push",
                &[
                    ("yes", Icon::CircleCheck, Tone::Success),
                    ("no", Icon::CircleX, Tone::Danger),
                ],
            )
            .toggleable(),
            Column::text("last_seen_at", "Last seen").sortable(),
            Column::text("created_at", "First paired").sortable().toggleable().hidden(),
        ],
        rows,
        search: search.clone(),
        searchable: true,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![
            Action::visit("logs", "Logs", "/devices/registered/{key}/logs")
                .icon(Icon::FileText)
                .icon_only(),
            Action::delete("delete", "Delete", "/devices/registered/{key}")
                .icon_only()
                .confirm(
                    "Delete device record",
                    Some("Removes this row from the registry only. It does not sign the device out - if the M3U TV app is still running it stays connected and will re-add itself on its next sync. Use Log out or Revoke access to sign it out."),
                    "Delete",
                ),
            Action::post("logout", "Log out", "/devices/registered/{key}/logout")
                .icon(Icon::Unlink)
                .icon_only()
                .confirm(
                    "Log out device",
                    Some("The M3U TV app on this device will be signed out and returned to the pairing screen. The credential keeps working, so the device can pair again straight away. Use Revoke access instead to also block it from pairing again."),
                    "Confirm",
                ),
            Action::post("revoke", "Revoke access", "/devices/registered/{key}/revoke")
                .icon(Icon::Ban)
                .icon_only()
                .variant(Variant::Destructive)
                .confirm(
                    "Revoke device access",
                    Some("The M3U TV app on this device will be signed out and blocked from pairing again with this playlist. The credential itself keeps working on other devices. Use Restore access, or delete the device row, to allow access again."),
                    "Confirm",
                ),
            Action::post("restore", "Restore access", "/devices/registered/{key}/restore")
                .icon(Icon::LockOpen)
                .icon_only()
                .confirm(
                    "Restore device access",
                    Some("This device will be allowed to pair again. It stays signed out until someone re-pairs it in the app."),
                    "Confirm",
                ),
        ],
        bulk_actions: vec![
            Action::post("logout", "Log out selected", "/devices/registered/logout")
                .icon(Icon::Unlink)
                .confirm("Log out selected devices", None, "Confirm"),
            Action::post("revoke", "Revoke access for selected", "/devices/registered/revoke")
                .icon(Icon::Ban)
                .confirm("Revoke access for selected devices", None, "Confirm"),
            Action::post("restore", "Restore access for selected", "/devices/registered/restore")
                .icon(Icon::LockOpen)
                .confirm("Restore access for selected devices", None, "Confirm"),
            Action::delete("delete", "Delete selected", "/devices/registered").confirm(
                "Delete selected",
                Some("Removes the selected rows from the registry only. Devices still running the app are not signed out and will re-add themselves on their next sync."),
                "Delete",
            ),
        ],
        record_action: Some("logs".to_owned()),
        poll: None,
        select_all: None,
        filters,
        empty: "No devices".to_owned(),
    };
    Ok(Registered { table }.render())
}

/// The devices a bulk action picked.
async fn selected(keys: &[String]) -> laravel::Result<Vec<TvDevice>> {
    let ids: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    TvDevice::query().filter(TvDevice::id.is_in(ids)).get().await
}

async fn find(id: i64) -> laravel::Result<TvDevice> {
    TvDevice::query().find(id).await?.or_abort(404)
}

pub async fn logout(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    access(&user).await?;
    crate::tv_devices::log_out_all(&[find(id).await?]).await?;
    toast("success", "Done", None)?;
    Ok(Redirect::back())
}

pub async fn revoke(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    access(&user).await?;
    crate::tv_devices::revoke_all(&[find(id).await?], fresh_timestamp().await?).await?;
    toast("success", "Done", None)?;
    Ok(Redirect::back())
}

pub async fn restore(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    access(&user).await?;
    crate::tv_devices::restore_all(&[find(id).await?], fresh_timestamp().await?).await?;
    toast("success", "Done", None)?;
    Ok(Redirect::back())
}

fn skipped_body(skipped: usize, key: &str) -> Option<String> {
    (skipped > 0).then(|| lang::trans(key, &[("count", &skipped)]))
}

pub async fn logout_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user).await?;
    let (done, skipped) = crate::tv_devices::log_out_all(&selected(&input.keys).await?).await?;
    let title = lang::trans(":count devices signed out", &[("count", &done.len())]);
    let body = skipped_body(skipped.len(), ":count skipped (older app or revoked)");
    toast("success", &title, body.as_deref())?;
    Ok(Redirect::back())
}

pub async fn revoke_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user).await?;
    let (done, skipped) =
        crate::tv_devices::revoke_all(&selected(&input.keys).await?, fresh_timestamp().await?).await?;
    let title = lang::trans(":count devices revoked", &[("count", &done.len())]);
    let body = skipped_body(skipped.len(), ":count skipped (older app or already revoked)");
    toast("success", &title, body.as_deref())?;
    Ok(Redirect::back())
}

pub async fn restore_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user).await?;
    let (done, _) = crate::tv_devices::restore_all(&selected(&input.keys).await?, fresh_timestamp().await?).await?;
    let title = lang::trans(":count devices restored", &[("count", &done.len())]);
    toast("success", &title, None)?;
    Ok(Redirect::back())
}

/// Removes the registry row only (its logs go with it).
pub async fn destroy(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    access(&user).await?;
    find(id).await?.delete().await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user).await?;
    for device in selected(&input.keys).await? {
        device.delete().await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// One upload in the Logs page's picker.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Upload {
    id: i64,
    label: String,
}

/// A device's diagnostic logs (the panel's Logs slide-over).
#[derive(Page)]
#[page("devices/Logs")]
pub struct Logs {
    title: String,
    uploads: Vec<Upload>,
    selected: Option<i64>,
    content: Option<String>,
    download_url: Option<String>,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct LogQuery {
    log: Option<i64>,
}

#[derive(db::FromRow)]
struct LogRow {
    id: i64,
    app_version: Option<String>,
    size_bytes: i32,
    created_at: Option<Timestamp>,
}

pub async fn logs(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<LogQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user).await?;
    let device = Device::query().find(id).await?.or_abort(404)?;
    let rows: Vec<LogRow> = db::table("tv_device_logs")
        .select(["id", "app_version", "size_bytes", "created_at"])
        .filter(col("tv_device_id").eq(device.id))
        .order_by(col("id").desc())
        .get()
        .await?;
    let uploads = rows
        .iter()
        .map(|log| Upload {
            id: log.id,
            label: lang::trans(
                ":date (v:version, :size)",
                &[
                    (
                        "date",
                        &log.created_at
                            .map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), "D, M j, Y g:i A"))
                            .unwrap_or_default(),
                    ),
                    (
                        "version",
                        &log.app_version
                            .clone()
                            .filter(|version| !version.is_empty())
                            .unwrap_or_else(|| "?".to_owned()),
                    ),
                    ("size", &numbers::file_size(log.size_bytes as i64, 0)),
                ],
            ),
        })
        .collect();
    let selected = query
        .log
        .filter(|picked| rows.iter().any(|log| log.id == *picked))
        .or_else(|| rows.first().map(|log| log.id));
    let content: Option<String> = match selected {
        Some(log) => {
            db::table("tv_device_logs")
                .filter(col("id").eq(log))
                .value("content")
                .await?
        }
        None => None,
    };
    let name = device
        .device_name
        .clone()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| lang::get("Unknown device"));
    Ok(Logs {
        title: lang::trans("Logs for :device", &[("device", &name)]),
        uploads,
        selected,
        content,
        download_url: selected.map(|log| format!("/devices/registered/{id}/logs/{log}/download")),
    }
    .render())
}

/// The Logs page's Download: the upload as a text file.
pub async fn download(
    Authenticated(user): Authenticated<User>,
    Params((id, log)): Params<(i64, i64)>,
) -> laravel::Result<Response> {
    access(&user).await?;
    let device = Device::query().find(id).await?.or_abort(404)?;
    #[derive(db::FromRow)]
    struct Content {
        content: String,
        created_at: Option<Timestamp>,
    }
    let log: Content = db::table("tv_device_logs")
        .select(["content", "created_at"])
        .filter(col("id").eq(log) & col("tv_device_id").eq(device.id))
        .first()
        .await?
        .or_abort(404)?;
    let stamp = log
        .created_at
        .map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), "Ymd-His"))
        .unwrap_or_default();
    let filename = format!("m3u-tv-{}-{stamp}.txt", device.device_id);
    Ok(Response::new(log.content.into_bytes())
        .with_header("content-type", "text/plain; charset=UTF-8")
        .with_header("content-disposition", format!("attachment; filename={filename}")))
}
