//! System Health (`SystemHealth`, admins only): `crate::support::system_health`'s report, a
//! section of details each, with Refresh and Delete PostgreSQL rollback copy.

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::Value;

use crate::http::handlers::ui::resource::{Action, Detail, Icon, Tone, Variant, toast};
use crate::jobs::DeletePostgresRollbackCopies;
use crate::models::User;
use crate::support::lang;
use crate::support::system_health::{self, file_size};

pub(super) fn routes(route: &mut Router) {
    route.get("/system-health", index);
    route.post("/system-health/refresh", refresh);
    route.delete("/system-health/postgres-rollback-copy", delete_rollback_copy);
}

/// A section of the report (Filament's `Section`).
#[typescript]
#[derive(Serialize)]
pub struct HealthSection {
    title: String,
    description: Option<String>,
    icon: Icon,
    collapsed: bool,
    details: Vec<Detail>,
}

#[derive(Page)]
#[page("system-health/Index")]
pub struct SystemHealth {
    subheading: String,
    actions: Vec<Action>,
    sections: Vec<HealthSection>,
}

fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.is_admin, 403)
}

/// `data_get($report, $path)`.
fn value<'a>(report: &'a Value, path: &str) -> &'a Value {
    path.split('.').fold(report, |value, key| &value[key])
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) if text.is_empty() => None,
        Value::String(text) => Some(text.clone()),
        other => Some(crate::support::json::to_string(other)),
    }
}

/// `entry()`: the value, or "Unknown".
fn entry(report: &Value, path: &str, label: &str) -> Detail {
    Detail::text(label, text(value(report, path)).unwrap_or_else(|| lang::get("Unknown")))
}

/// `toggleEntry()`: Enabled (or `on`) and Disabled (or `off`) as badges.
fn toggle(
    report: &Value,
    path: &str,
    label: &str,
    labels: Option<(&str, &str)>,
    warn_when_on: bool,
    off_tone: Tone,
) -> Detail {
    let (on, off) = labels.unwrap_or(("Enabled", "Disabled"));
    let state = crate::support::json::truthy(value(report, path));
    if state {
        Detail::badge(
            label,
            lang::get(on),
            if warn_when_on { Tone::Warning } else { Tone::Success },
        )
    } else {
        Detail::badge(label, lang::get(off), off_tone)
    }
}

/// `placementEntry()`.
fn placement(report: &Value, path: &str, label: &str) -> Detail {
    if value(report, path) == "external" {
        Detail::badge(label, lang::get("External"), Tone::Info)
    } else {
        Detail::badge(label, lang::get("Embedded"), Tone::Gray)
    }
}

fn size(report: &Value, path: &str, label: &str) -> Detail {
    match value(report, path).as_u64() {
        Some(bytes) => Detail::text(label, file_size(bytes)),
        None => Detail::text(label, lang::get("Unknown")),
    }
}

/// `statusColor()`.
fn status_tone(status: &str) -> Tone {
    match status {
        "running" => Tone::Success,
        "stopped" => Tone::Danger,
        "external" => Tone::Info,
        _ => Tone::Gray,
    }
}

/// `CarbonInterval::seconds($state)->cascade()->forHumans(short: true, parts: 3)`.
fn uptime(seconds: u64) -> String {
    let units = [("w", 604_800), ("d", 86_400), ("h", 3_600), ("m", 60), ("s", 1)];
    let mut left = seconds;
    let mut parts = Vec::new();
    for (unit, length) in units {
        if left >= length {
            parts.push(format!("{}{unit}", left / length));
            left %= length;
        }
        if parts.len() == 3 {
            break;
        }
    }
    if parts.is_empty() {
        "0s".to_owned()
    } else {
        parts.join(" ")
    }
}

/// `postgresUpgradeSummary()`.
fn postgres_upgrade_summary(report: &Value) -> Option<String> {
    let postgres = value(report, "database.embedded_postgres");
    if let Some(warning) = text(&postgres["warning"]) {
        return Some(warning);
    }
    let from = text(&postgres["upgrade_from"]).unwrap_or_default();
    let to = text(&postgres["upgrade_to"]).unwrap_or_default();
    match postgres["upgrade_result"].as_str() {
        Some("upgraded") => Some(lang::trans(
            "Upgraded from :from to :to",
            &[("from", &from), ("to", &to)],
        )),
        Some("rolled_back") => Some(lang::trans(
            "Rolled back from :from to :to",
            &[("from", &from), ("to", &to)],
        )),
        Some("failed") => Some(lang::trans(
            "Upgrade to :to failed: :message",
            &[
                ("to", &to),
                ("message", &text(&postgres["upgrade_message"]).unwrap_or_default()),
            ],
        )),
        _ => None,
    }
}

fn section(title: &str, icon: Icon, details: Vec<Detail>) -> HealthSection {
    HealthSection {
        title: lang::get(title),
        description: None,
        icon,
        collapsed: false,
        details,
    }
}

fn sections(report: &Value) -> Vec<HealthSection> {
    let checks = value(report, "checks")
        .as_array()
        .into_iter()
        .flatten()
        .map(|check| {
            let ok = check["ok"].as_bool().unwrap_or(false);
            Detail::badge(
                check["label"].as_str().unwrap_or_default(),
                text(&check["detail"]).unwrap_or_default(),
                if ok { Tone::Success } else { Tone::Danger },
            )
        })
        .collect();

    let services = value(report, "services");
    let mut service_details = Vec::new();
    if services.is_null() {
        service_details.push(Detail::text(
            "Status",
            lang::get("Service status is only available when running in the m3u-editor Docker container."),
        ));
    } else {
        for (key, label) in [
            ("nginx", "NGINX"),
            ("php_fpm", "PHP-FPM"),
            ("queue", "Queue worker (Horizon)"),
            ("rust_queue", "Rust queue worker"),
            ("rust_http", "Rust HTTP server"),
            ("websocket", "Websockets (Reverb)"),
            ("scheduler", "Scheduler (cron)"),
            ("postgresql", "PostgreSQL"),
            ("redis", "Redis"),
            ("m3u_proxy", "M3U Proxy"),
            ("network_broadcast", "Network broadcast worker"),
        ] {
            let status = services[key].as_str().unwrap_or("disabled");
            let shown = match status {
                "running" => "Running",
                "stopped" => "Stopped",
                "external" => "External",
                _ => "Disabled",
            };
            service_details.push(Detail::badge(label, lang::get(shown), status_tone(status)));
        }
    }

    let memory = match (
        value(report, "os.memory_available").as_u64(),
        value(report, "os.memory_total").as_u64().filter(|total| *total > 0),
    ) {
        (Some(available), Some(total)) => lang::trans(
            ":free free of :total",
            &[("free", &file_size(available)), ("total", &file_size(total))],
        ),
        _ => lang::get("Unknown"),
    };
    let container = if value(report, "os.container").as_bool().unwrap_or(false) {
        lang::get("Yes")
    } else {
        lang::get("No")
    };

    let mut database = vec![
        entry(report, "database.driver", "Driver"),
        toggle(
            report,
            "database.connected",
            "Status",
            Some(("Connected", "Unavailable")),
            false,
            Tone::Danger,
        ),
        entry(report, "database.server_version", "Server version"),
        entry(report, "database.database", "Database"),
        entry(report, "database.host", "Host"),
        placement(report, "database.placement", "Location"),
        size(report, "database.size", "Size"),
    ];
    let postgres = value(report, "database.embedded_postgres");
    if !postgres.is_null() {
        database.push(entry(
            report,
            "database.embedded_postgres.active_version",
            "PostgreSQL version",
        ));
        let failed = postgres["upgrade_result"] == "failed" || text(&postgres["warning"]).is_some();
        let summary = postgres_upgrade_summary(report).unwrap_or_else(|| lang::get("No upgrade has run"));
        database.push(if failed {
            Detail::badge("Last upgrade result", summary, Tone::Danger)
        } else {
            Detail::text("Last upgrade result", summary)
        });
        if crate::support::json::truthy(&postgres["has_retained_copies"]) {
            database.push(size(
                report,
                "database.embedded_postgres.retained_bytes",
                "Rollback copy size",
            ));
        }
    }

    let proxy_enabled = crate::support::json::truthy(value(report, "proxy.enabled"));
    let proxy_status = match (
        proxy_enabled,
        crate::support::json::truthy(value(report, "proxy.reachable")),
    ) {
        (false, _) => ("disabled", "Disabled"),
        (true, true) => ("running", "Connected"),
        (true, false) => ("stopped", "Unavailable"),
    };
    let mut proxy = vec![Detail::badge(
        "Status",
        lang::get(proxy_status.1),
        status_tone(proxy_status.0),
    )];
    if proxy_enabled {
        let or_disabled = |path: &str, label: &str| {
            Detail::text(
                label,
                text(value(report, path)).unwrap_or_else(|| lang::get("Disabled")),
            )
        };
        proxy.extend([
            placement(report, "proxy.mode", "Mode"),
            entry(report, "proxy.version", "Version"),
            entry(report, "proxy.python_version", "Python"),
            entry(report, "proxy.ffmpeg_version", "FFmpeg"),
            or_disabled("proxy.streamlink_version", "Streamlink"),
            or_disabled("proxy.ytdlp_version", "yt-dlp"),
            or_disabled("proxy.hardware_acceleration", "Hardware acceleration"),
        ]);
    }

    vec![
        section("Health checks", Icon::ShieldCheck, checks),
        HealthSection {
            description: Some(lang::get("Processes managed by the container's supervisor.")),
            ..section("Container services", Icon::Server, service_details)
        },
        section(
            "Application",
            Icon::Layers,
            vec![
                entry(report, "application.version", "Version"),
                entry(report, "application.latest_version", "Latest version"),
                entry(report, "application.branch", "Branch"),
                entry(report, "application.commit", "Commit"),
                entry(report, "application.build_date", "Build date"),
                entry(report, "application.environment", "Environment"),
                toggle(report, "application.debug", "Debug mode", None, true, Tone::Gray),
                entry(report, "application.timezone", "Timezone"),
                entry(report, "application.url", "URL"),
                entry(report, "application.worker_version", "Rust app"),
            ],
        ),
        section(
            "Operating system",
            Icon::Cpu,
            vec![
                entry(report, "os.name", "Operating system"),
                entry(report, "os.kernel", "Kernel"),
                entry(report, "os.architecture", "Architecture"),
                entry(report, "os.hostname", "Hostname"),
                Detail::text("Docker container", container),
                entry(report, "os.cpu_count", "CPU cores"),
                Detail::text("Memory", memory),
                size(report, "os.disk_free", "Disk free"),
                entry(report, "os.load_average", "Load average"),
                Detail::text(
                    "Uptime",
                    value(report, "os.uptime_seconds")
                        .as_u64()
                        .map_or_else(|| lang::get("Unknown"), uptime),
                ),
                entry(report, "os.ffmpeg_version", "FFmpeg"),
                entry(report, "os.nginx_version", "NGINX"),
                toggle(
                    report,
                    "os.comskip",
                    "Comskip",
                    Some(("Installed", "Not installed")),
                    false,
                    Tone::Gray,
                ),
            ],
        ),
        section("Database", Icon::HardDrive, database),
        section(
            "Cache & queue",
            Icon::Zap,
            vec![
                entry(report, "cache.cache_driver", "Cache driver"),
                entry(report, "cache.queue_driver", "Queue driver"),
                entry(report, "cache.session_driver", "Session driver"),
                entry(report, "cache.broadcast_driver", "Broadcast driver"),
                toggle(
                    report,
                    "cache.redis_connected",
                    "Redis",
                    Some(("Connected", "Unavailable")),
                    false,
                    Tone::Danger,
                ),
                entry(report, "cache.redis_version", "Redis version"),
                entry(report, "cache.redis_memory", "Redis memory"),
                entry(report, "cache.redis_host", "Redis host"),
                placement(report, "cache.redis_placement", "Redis location"),
            ],
        ),
        section("M3U Proxy", Icon::ArrowLeftRight, proxy),
    ]
}

fn page(report: &Value) -> SystemHealth {
    let mut actions = vec![
        Action::post("refresh", "Refresh", "/system-health/refresh")
            .icon(Icon::RefreshCw)
            .variant(Variant::Outline),
    ];
    let postgres = value(report, "database.embedded_postgres");
    if crate::support::json::truthy(&postgres["has_retained_copies"]) {
        let bytes = postgres["retained_bytes"].as_u64().unwrap_or(0);
        actions.push(
            Action::delete(
                "deletePostgresRollbackCopy",
                "Delete PostgreSQL rollback copy",
                "/system-health/postgres-rollback-copy",
            )
            .icon(Icon::Trash2)
            .confirm(
                "Delete PostgreSQL rollback copy",
                Some(&lang::trans(
                    "This permanently deletes the retained PostgreSQL cluster(s) from the previous version (about :size). You will no longer be able to roll back to it. The currently active PostgreSQL cluster is not affected.",
                    &[("size", &file_size(bytes))],
                )),
                "Confirm",
            ),
        );
    }
    SystemHealth {
        subheading: lang::trans(
            "Generated :time",
            &[("time", &text(value(report, "generated_at")).unwrap_or_default())],
        ),
        actions,
        sections: sections(report),
    }
}

pub async fn index(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let report = system_health::report(false).await;
    Ok(page(&report).render())
}

pub async fn refresh(Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    access(&user)?;
    system_health::report(true).await;
    toast("success", "System health refreshed", None)?;
    Ok(Redirect::back())
}

pub async fn delete_rollback_copy(Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    access(&user)?;
    DeletePostgresRollbackCopies {}.dispatch().await?;
    toast(
        "success",
        "Deleting PostgreSQL rollback copy",
        Some("You will be notified when it is complete."),
    )?;
    Ok(Redirect::back())
}

#[cfg(test)]
mod tests {
    #[test]
    fn uptime_reads_as_carbon_short_parts() {
        assert_eq!(super::uptime(0), "0s");
        assert_eq!(super::uptime(90_061), "1d 1h 1m");
        assert_eq!(super::uptime(694_861), "1w 1d 1h");
    }
}
