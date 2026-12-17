//! System Health (`SystemHealthService`): the pass/fail checks and the fuller report the Tools >
//! System Health page shows, about this app, the machine or container it runs in, the database,
//! Redis, the m3u-proxy and the container's services. The PHP section isn't reported: the PHP
//! app is going away, and its SAPI's settings can't be read from here.

use std::path::{Path, PathBuf};
use std::time::Duration;

use laravel::db;
use laravel::redis::{self, client::AsyncCommands};
use regex::Regex;
use serde_json::{Value, json};

use super::{php_cache, update_check, version};

/// The report's cache key, apart from PHP's `system_health_report` (whose report has a PHP
/// section this one doesn't).
const REPORT_CACHE_KEY: &str = "rust_system_health_report";

const REPORT_TTL_SECONDS: i64 = 30;

/// `LOW_DISK_THRESHOLD_BYTES`: only free space is reported (the container overlay's total is
/// unreliable), so "low disk" is an absolute floor.
const LOW_DISK_THRESHOLD_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// `config('database.embedded_postgres_status_path')`: what `pg-cluster.sh` writes on boot.
const EMBEDDED_POSTGRES_STATUS_PATH: &str = "/var/lib/postgresql/data/.m3ue-postgres-status.json";

/// `PROCESS_PATTERNS`: the container's supervisord processes, matched against each
/// `/proc/<pid>/cmdline` (postgres rewrites its title).
const PROCESS_PATTERNS: &[(&str, &str)] = &[
    ("supervisord", r"(^|/)supervisord(\s|$)"),
    ("web_server", r"(^|/)caddy run(\s|$)"),
    ("queue", r"m3ue-worker (app:)?horizon(\s|$)"),
    ("http", r"m3ue-worker serve(\s|$)"),
    ("websocket", r"m3ue-worker reverb:start"),
    ("scheduler", r"m3ue-worker schedule:work(\s|$)"),
    ("postgresql", r"^(\S*/)?postgres(\s|:|$)"),
    ("redis", r"(^|/)redis-server(\s|$)"),
    ("m3u_proxy", r"m3u-proxy/main\.py"),
    ("network_broadcast", r"m3ue-worker network:broadcast(\s|$)"),
];

/// The report, from the cache unless `refresh` (or it's older than 30 seconds).
pub async fn report(refresh: bool) -> Value {
    if !refresh && let Some(cached) = php_cache::get(REPORT_CACHE_KEY).await {
        return cached;
    }
    let report = json!({
        "checks": checks().await,
        "application": application_info().await,
        "os": os_info().await,
        "database": database_info().await,
        "cache": cache_info().await,
        "proxy": proxy_info().await,
        "services": services(),
        "generated_at": crate::support::app_time::wall_clock(
            crate::support::app_time::instant(),
            &crate::support::settings::GeneralSettings::load()
                .await
                .map(|settings| settings.timezone())
                .unwrap_or(laravel::time::tz::TimeZone::UTC),
        )
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string(),
    });
    php_cache::put(REPORT_CACHE_KEY, &report, REPORT_TTL_SECONDS).await;
    report
}

/// `checks()`: the pass/fail rows.
pub async fn checks() -> Vec<Value> {
    let mut checks = Vec::new();

    let installed = version::version();
    let remote = php_cache::get("app.remoteVersion")
        .await
        .and_then(|remote| remote.as_str().map(str::to_owned))
        .unwrap_or_default();
    let update_available = !remote.is_empty() && update_check::version_compare(&installed, &remote).is_lt();
    checks.push(check(
        "version",
        "Version",
        !update_available,
        if update_available {
            "Update available"
        } else {
            "Up to date"
        },
    ));

    let database_ok = database_connected().await;
    checks.push(check(
        "database",
        "Database",
        database_ok,
        if database_ok { "pgsql" } else { "Unavailable" },
    ));

    // Only when pg-cluster.sh's last boot hit a problem (a failed upgrade, or a warning)
    if let Some(status) = embedded_postgres_status() {
        let failed = status["upgrade"]["result"] == "failed";
        let warning = status.get("warning").is_some_and(crate::support::json::filled);
        if failed || warning {
            let detail = if failed {
                crate::support::lang::trans(
                    "Upgrade to :version failed",
                    &[("version", &status["upgrade"]["to"].as_str().unwrap_or("?"))],
                )
            } else {
                crate::support::lang::get("Warning")
            };
            checks.push(json!({
                "key": "postgres_upgrade",
                "label": crate::support::lang::get("PostgreSQL upgrade"),
                "ok": false,
                "detail": detail,
            }));
        }
    }

    let redis_ok = redis_ping().await;
    checks.push(check(
        "redis",
        "Redis",
        redis_ok,
        if redis_ok { "Connected" } else { "Unavailable" },
    ));

    let app = &laravel::config().app;
    let debug = app.debug;
    let production = app.env.as_str() == "production";
    checks.push(json!({
        "key": "debug",
        "label": crate::support::lang::get("Debug mode"),
        "ok": !(debug && production),
        "detail": match (debug, production) {
            (false, _) => crate::support::lang::get("Disabled"),
            (true, true) => crate::support::lang::get("Enabled"),
            (true, false) => crate::support::lang::trans("Enabled (:env)", &[("env", &app.env.as_str())]),
        },
    }));

    let free = disk_free(&version::base_path()).await;
    checks.push(json!({
        "key": "disk",
        "label": crate::support::lang::get("Disk free"),
        "ok": free.is_none_or(|free| free >= LOW_DISK_THRESHOLD_BYTES),
        "detail": match free {
            Some(free) => crate::support::lang::trans(":size free", &[("size", &file_size(free))]),
            None => crate::support::lang::get("Unknown"),
        },
    }));

    checks
}

fn check(key: &str, label: &str, ok: bool, detail: &str) -> Value {
    json!({
        "key": key,
        "label": crate::support::lang::get(label),
        "ok": ok,
        "detail": crate::support::lang::get(detail),
    })
}

/// `Number::fileSize($bytes, precision: 1)`.
pub fn file_size(bytes: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < units.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    let formatted = format!("{size:.1}");
    let formatted = formatted.strip_suffix(".0").unwrap_or(&formatted);
    format!("{formatted} {}", units[unit])
}

async fn application_info() -> Value {
    let base = version::base_path();
    let app = &laravel::config().app;
    let remote = php_cache::get("app.remoteVersion")
        .await
        .and_then(|remote| remote.as_str().map(str::to_owned))
        .filter(|remote| !remote.is_empty());
    let git = git_info(&base);
    json!({
        "version": version::version(),
        "latest_version": remote,
        "branch": version::branch(&base),
        "commit": git.commit.map(|commit| commit.chars().take(12).collect::<String>()),
        "build_date": git.build_date,
        "environment": app.env.as_str(),
        "debug": app.debug,
        "timezone": crate::support::settings::GeneralSettings::load()
            .await
            .ok()
            .map(|settings| settings.timezone().iana_name().unwrap_or("UTC").to_owned()),
        "url": app.url,
        "worker_version": env!("CARGO_PKG_VERSION"),
    })
}

/// `GitInfoService`'s commit and build date: the `.git-info` file a Docker build writes, else
/// `GIT_COMMIT`, else the checkout's `HEAD`.
struct GitInfo {
    commit: Option<String>,
    build_date: Option<String>,
}

fn git_info(base: &Path) -> GitInfo {
    if let Ok(info) = std::fs::read_to_string(base.join(".git-info")) {
        let field = |name: &str| {
            info.trim().lines().find_map(|line| {
                let (key, value) = line.split_once('=')?;
                (key.eq_ignore_ascii_case(name) && !value.is_empty()).then(|| value.to_owned())
            })
        };
        return GitInfo {
            commit: field("git_commit"),
            build_date: field("build_date"),
        };
    }
    if let Some(commit) = crate::config::editor().git_commit.filter(|commit| !commit.is_empty()) {
        return GitInfo {
            commit: Some(commit),
            build_date: None,
        };
    }
    let git = base.join(".git");
    let commit = std::fs::read_to_string(git.join("HEAD")).ok().and_then(|head| {
        let head = head.trim();
        match head.strip_prefix("ref: ") {
            Some(reference) => std::fs::read_to_string(git.join(reference))
                .ok()
                .map(|commit| commit.trim().to_owned()),
            None => Some(head.to_owned()),
        }
    });
    GitInfo {
        commit: commit.filter(|commit| !commit.is_empty()),
        build_date: None,
    }
}

fn read_file(path: impl AsRef<Path>) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// A command's stdout and stderr, within 5 seconds.
pub(crate) async fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let mut command = tokio::process::Command::new(program);
    command.args(args).kill_on_drop(true);
    let output = laravel::task::timeout(Duration::from_secs(5), command.output())
        .await
        .ok()?
        .ok()?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    Some(text)
}

async fn first_line(program: &str, args: &[&str]) -> Option<String> {
    command_output(program, args)
        .await
        .and_then(|output| output.lines().next().map(|line| line.trim().to_owned()))
        .filter(|line| !line.is_empty())
}

/// `disk_free_space($path)`, from `df`.
async fn disk_free(path: &Path) -> Option<u64> {
    let output = command_output("df", &["-Pk", path.to_str()?]).await?;
    let line = output.lines().nth(1)?;
    let available: u64 = line.split_whitespace().nth(3)?.parse().ok()?;
    Some(available * 1024)
}

fn is_executable(path: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// `binaryVersion()`: a binary's version, from its output (stdout, then stderr).
async fn binary_version(path: &str, pattern: &str, flag: &str) -> Option<String> {
    if !is_executable(path) {
        return None;
    }
    let output = command_output(path, &[flag]).await?;
    let pattern = Regex::new(pattern).ok()?;
    pattern.captures(&output).map(|captures| captures[1].to_owned())
}

async fn os_info() -> Value {
    let os_release = read_file("/etc/os-release").unwrap_or_default();
    let pretty = Regex::new(r#"(?m)^PRETTY_NAME="?([^"\n]+)"?$"#)
        .ok()
        .and_then(|pattern| pattern.captures(&os_release).map(|captures| captures[1].to_owned()));
    let system = first_line("uname", &["-s"]).await;
    let kernel = first_line("uname", &["-r"]).await;
    let containerized = Path::new("/.dockerenv").exists();

    // /proc/meminfo and /proc/cpuinfo show the host's totals, so a container's cgroup limits
    // come first
    let container_memory = if containerized { container_memory() } else { None };
    let meminfo = read_file("/proc/meminfo").unwrap_or_default();
    let memory_kb = |field: &str| {
        Regex::new(&format!(r"(?m)^{field}:\s+(\d+)\s+kB"))
            .ok()?
            .captures(&meminfo)
            .and_then(|captures| captures[1].parse::<u64>().ok())
            .map(|kb| kb * 1024)
    };
    let cpu_count = if containerized { container_cpu_count() } else { None }.or_else(|| {
        let count = read_file("/proc/cpuinfo")?
            .lines()
            .filter(|line| line.starts_with("processor") && line.contains(':'))
            .count();
        (count > 0).then_some(count as u64)
    });
    let uptime = if containerized {
        container_uptime_seconds()
    } else {
        None
    }
    .or_else(|| {
        read_file("/proc/uptime")?
            .split_whitespace()
            .next()?
            .parse::<f64>()
            .ok()
            .map(|seconds| seconds as u64)
    });
    let load = read_file("/proc/loadavg").and_then(|load| {
        let parts: Vec<f64> = load
            .split_whitespace()
            .take(3)
            .filter_map(|part| part.parse().ok())
            .collect();
        (parts.len() == 3).then(|| {
            parts
                .iter()
                .map(|value| format!("{value:.2}"))
                .collect::<Vec<_>>()
                .join(" / ")
        })
    });
    let editor = crate::config::editor();
    let caddy = binary_version("/usr/sbin/caddy", r"v?(\d+\.\d+\.\d+\S*)", "version").await;
    json!({
        "name": pretty.or_else(|| match (&system, &kernel) {
            (Some(system), Some(kernel)) => Some(format!("{system} {kernel}")),
            _ => None,
        }),
        "kernel": kernel,
        "architecture": std::env::consts::ARCH,
        "hostname": read_file("/proc/sys/kernel/hostname")
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .or(first_line("hostname", &[]).await),
        "container": containerized,
        "cpu_count": cpu_count,
        "memory_total": container_memory.map(|(total, _)| total).or_else(|| memory_kb("MemTotal")),
        "memory_available": container_memory.map(|(_, available)| available).or_else(|| memory_kb("MemAvailable")),
        "load_average": load,
        "uptime_seconds": uptime,
        "disk_free": disk_free(&version::base_path()).await,
        "ffmpeg_version": binary_version(&editor.dvr_ffmpeg_path(), r"ffmpeg version (\S+)", "-version").await,
        "caddy_version": caddy,
        "comskip": is_executable(&editor.comskip_path()),
    })
}

/// `containerMemory()`: the cgroup's limit and what's left of it, or `None` when unlimited.
fn container_memory() -> Option<(u64, u64)> {
    if let Some(max) = read_file("/sys/fs/cgroup/memory.max") {
        let max = max.trim();
        let current = read_file("/sys/fs/cgroup/memory.current")?;
        if max == "max" {
            return None;
        }
        let total: u64 = max.parse().ok()?;
        let used: u64 = current.trim().parse().unwrap_or(0);
        return Some((total, total.saturating_sub(used)));
    }
    let limit = read_file("/sys/fs/cgroup/memory/memory.limit_in_bytes")?;
    let usage = read_file("/sys/fs/cgroup/memory/memory.usage_in_bytes")?;
    let total: u64 = limit.trim().parse().ok()?;
    // An unconstrained cgroup v1 reports a huge sentinel rather than "max"
    if total == 0 || total > (i64::MAX / 2) as u64 {
        return None;
    }
    let used: u64 = usage.trim().parse().unwrap_or(0);
    Some((total, total.saturating_sub(used)))
}

/// `containerCpuCount()`: the cores the container may use, from its CFS quota or cpuset (the
/// narrower of the two).
fn container_cpu_count() -> Option<u64> {
    let quota_count = |quota: &str, period: &str| -> Option<u64> {
        let quota: i64 = quota.trim().parse().ok()?;
        let period: i64 = period.trim().parse().ok()?;
        (quota > 0 && period > 0).then(|| ((quota as f64 / period as f64).ceil() as u64).max(1))
    };
    let mut quota = read_file("/sys/fs/cgroup/cpu.max").and_then(|max| {
        let mut parts = max.split_whitespace();
        let quota = parts.next()?;
        if quota == "max" {
            return None;
        }
        quota_count(quota, parts.next()?)
    });
    if quota.is_none() {
        quota = match (
            read_file("/sys/fs/cgroup/cpu/cpu.cfs_quota_us"),
            read_file("/sys/fs/cgroup/cpu/cpu.cfs_period_us"),
        ) {
            (Some(quota), Some(period)) => quota_count(&quota, &period),
            _ => None,
        };
    }
    let cpuset = read_file("/sys/fs/cgroup/cpuset.cpus.effective")
        .or_else(|| read_file("/sys/fs/cgroup/cpuset/cpuset.cpus"))
        .map(|cpuset| count_cpu_set(cpuset.trim()));
    match (quota, cpuset) {
        (Some(quota), Some(cpuset)) => Some(quota.min(cpuset)),
        (quota, cpuset) => quota.or(cpuset),
    }
}

/// `countCpuSet()`: "0-2,5" as a core count.
fn count_cpu_set(cpuset: &str) -> u64 {
    let mut count: i64 = 0;
    for range in cpuset.split(',') {
        if let Some((start, end)) = range.split_once('-') {
            count += end.trim().parse::<i64>().unwrap_or(0) - start.trim().parse::<i64>().unwrap_or(0) + 1;
        } else if !range.is_empty() {
            count += 1;
        }
    }
    if count == 0 { 1 } else { count as u64 }
}

/// `containerUptimeSeconds()`: from PID 1's start, since `/proc/uptime` is the host's.
fn container_uptime_seconds() -> Option<u64> {
    let started = std::fs::metadata("/proc/1").ok()?.modified().ok()?;
    Some(started.elapsed().map_or(0, |elapsed| elapsed.as_secs()))
}

/// A one-value query the builder has no form for (`select 1`, `pg_database_size()`, `show`).
async fn scalar<T: db::Decode>(sql: &'static str) -> Option<T> {
    db::default_connection()
        .ok()?
        .query(sql)
        .scalar::<T>()
        .await
        .ok()
        .flatten()
}

async fn database_connected() -> bool {
    scalar::<i32>("select 1").await.is_some()
}

async fn redis_ping() -> bool {
    let Ok(mut connection) = redis::connection(php_cache::CONNECTION) else {
        return false;
    };
    connection.ping::<String>().await.is_ok()
}

/// `placement()`: embedded when the host points back at this container.
fn placement(host: &str) -> &'static str {
    if ["", "localhost", "127.0.0.1", "::1"].contains(&host.trim().to_lowercase().as_str()) {
        "embedded"
    } else {
        "external"
    }
}

async fn database_info() -> Value {
    let connected = database_connected().await;
    let client = crate::config::postgres_client().ok();
    let host = client.as_ref().map(|client| client.host.clone()).unwrap_or_default();
    let placement = placement(&host);
    let size = if connected {
        scalar::<i64>("select pg_database_size(current_database())").await
    } else {
        None
    };
    let server_version = if connected {
        scalar::<String>("show server_version").await
    } else {
        None
    };
    json!({
        "driver": "pgsql",
        "connected": connected,
        "server_version": server_version,
        "database": client.as_ref().map(|client| client.database.clone()),
        "host": host,
        "placement": placement,
        "size": size,
        "embedded_postgres": if placement == "embedded" { embedded_postgres_info().await } else { Value::Null },
    })
}

/// `EmbeddedPostgresStatus::read()`.
pub fn embedded_postgres_status() -> Option<Value> {
    serde_json::from_str::<Value>(&read_file(EMBEDDED_POSTGRES_STATUS_PATH)?)
        .ok()
        .filter(Value::is_object)
}

/// A cluster `pg-cluster.sh` retained for rollback.
pub struct RetainedCopy {
    pub kind: &'static str,
    pub path: PathBuf,
    pub bytes: u64,
}

fn mount_path() -> PathBuf {
    Path::new(EMBEDDED_POSTGRES_STATUS_PATH)
        .parent()
        .map_or_else(|| PathBuf::from("/"), Path::to_path_buf)
}

fn size_cache_key(path: &Path) -> String {
    use sha2::Digest;
    // `md5($path)`'s role is only a key; any stable digest of the path does
    let digest = sha2::Sha256::digest(path.to_string_lossy().as_bytes());
    format!("embedded_postgres_retained_size:{}", hex(&digest[..16]))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Every file's size under `path`, skipping the top-level entries `skip` names.
fn directory_size(path: &Path, skip: &dyn Fn(&str) -> bool) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut size = 0;
    for entry in entries.flatten() {
        if skip(&entry.file_name().to_string_lossy()) {
            continue;
        }
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            size += directory_size(&entry.path(), &|_| false);
        } else if kind.is_file() {
            size += entry.metadata().map_or(0, |metadata| metadata.len());
        }
    }
    size
}

/// A retained copy's size, cached for five minutes (it only changes when it's deleted).
async fn cached_size(path: &Path, root_cluster: bool) -> u64 {
    let key = size_cache_key(path);
    if let Some(size) = php_cache::get(&key).await.and_then(|size| size.as_u64()) {
        return size;
    }
    let owned = path.to_path_buf();
    let size = laravel::task::spawn_blocking(move || {
        let nested = Regex::new(r"^pg\d+(\.rolled-back-.*)?$").expect("valid pattern");
        if root_cluster {
            directory_size(&owned, &|name| nested.is_match(name))
        } else {
            directory_size(&owned, &|_| false)
        }
    })
    .await
    .unwrap_or(0);
    php_cache::put(&key, &json!(size), 300).await;
    size
}

/// `retainedCopies()`: the pre-upgrade cluster left at the mount root once the active one moved
/// to `pg<N>/`, and any `pg<N>.rolled-back-<timestamp>` directories.
pub async fn retained_copies() -> Vec<RetainedCopy> {
    let mount = mount_path();
    let mut copies = Vec::new();
    let active = embedded_postgres_status().and_then(|status| status["active_path"].as_str().map(PathBuf::from));
    if active.is_some_and(|active| active != mount) && mount.join("PG_VERSION").exists() {
        copies.push(RetainedCopy {
            kind: "previous_cluster",
            bytes: cached_size(&mount, true).await,
            path: mount.clone(),
        });
    }
    let rolled_back = Regex::new(r"^pg\d+\.rolled-back-").expect("valid pattern");
    if let Ok(entries) = std::fs::read_dir(&mount) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if rolled_back.is_match(&name) && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                let path = entry.path();
                copies.push(RetainedCopy {
                    kind: "rolled_back",
                    bytes: cached_size(&path, false).await,
                    path,
                });
            }
        }
    }
    copies
}

/// `ROOT_CLUSTER_ENTRIES`: the only names a root cluster's delete removes (`PG_VERSION` first,
/// so an interrupted delete never leaves something that looks like a cluster).
const ROOT_CLUSTER_ENTRIES: &[&str] = &[
    "PG_VERSION",
    "base",
    "global",
    "pg_wal",
    "pg_xact",
    "pg_multixact",
    "pg_subtrans",
    "pg_twophase",
    "pg_commit_ts",
    "pg_notify",
    "pg_replslot",
    "pg_serial",
    "pg_snapshots",
    "pg_stat",
    "pg_stat_tmp",
    "pg_logical",
    "pg_tblspc",
    "pg_dynshmem",
    "postgresql.conf",
    "postgresql.auto.conf",
    "pg_hba.conf",
    "pg_ident.conf",
    "postmaster.opts",
    "postmaster.pid",
    "pg_control",
];

/// `deleteRetainedCopies()`: never the active cluster, which a retained copy by definition
/// isn't.
pub async fn delete_retained_copies() -> std::io::Result<()> {
    let mount = mount_path();
    for copy in retained_copies().await {
        php_cache::forget_many(&[size_cache_key(&copy.path)]).await;
        if copy.kind == "rolled_back" {
            std::fs::remove_dir_all(&copy.path)?;
            continue;
        }
        for entry in ROOT_CLUSTER_ENTRIES {
            let target = mount.join(entry);
            if target.is_dir() {
                std::fs::remove_dir_all(&target)?;
            } else if target.exists() {
                std::fs::remove_file(&target)?;
            }
        }
    }
    Ok(())
}

async fn embedded_postgres_info() -> Value {
    let Some(status) = embedded_postgres_status() else {
        return Value::Null;
    };
    let retained = retained_copies().await;
    json!({
        "active_version": status["active_version"],
        "upgrade_result": status["upgrade"]["result"],
        "upgrade_from": status["upgrade"]["from"],
        "upgrade_to": status["upgrade"]["to"],
        "upgrade_at": status["upgrade"]["at"],
        "upgrade_message": status["upgrade"]["message"],
        "warning": status["warning"],
        "retained_bytes": retained.iter().map(|copy| copy.bytes).sum::<u64>(),
        "has_retained_copies": !retained.is_empty(),
    })
}

/// One `INFO` section from Redis, as `field:value` pairs.
async fn redis_info(section: &str) -> Vec<(String, String)> {
    let Ok(mut connection) = redis::connection(php_cache::CONNECTION) else {
        return Vec::new();
    };
    let Ok(info) = redis::client::cmd("INFO")
        .arg(section)
        .query_async::<String>(&mut connection)
        .await
    else {
        return Vec::new();
    };
    info.lines()
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key.to_owned(), value.trim().to_owned()))
        .collect()
}

async fn cache_info() -> Value {
    let config = laravel::config();
    let cache_driver = config
        .cache
        .stores
        .get(&config.cache.default)
        .map(|store| store.driver().to_owned());
    let queue_driver = config
        .queue
        .connections
        .get(&config.queue.default)
        .map(|connection| connection.driver().to_owned());
    let session_driver = format!("{:?}", config.session.driver).to_lowercase();
    let connected = redis_ping().await;
    let field = |info: &[(String, String)], key: &str| {
        info.iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
    };
    let (server, memory) = if connected {
        (redis_info("server").await, redis_info("memory").await)
    } else {
        (Vec::new(), Vec::new())
    };
    let editor = crate::config::editor();
    let host = editor.redis_host.clone().unwrap_or_else(|| "127.0.0.1".to_owned());
    let port = editor.redis_server_port.clone().unwrap_or_else(|| "36790".to_owned());
    json!({
        "cache_driver": cache_driver,
        "queue_driver": queue_driver,
        "session_driver": session_driver,
        "broadcast_driver": config.broadcasting.default,
        "redis_used": true,
        "redis_connected": connected,
        "redis_version": field(&server, "redis_version"),
        "redis_memory": field(&memory, "used_memory_human"),
        "redis_host": format!("{host}:{port}"),
        "redis_placement": placement(&host),
    })
}

async fn proxy_info() -> Value {
    if !crate::xtream::features::proxy_integration_enabled() {
        return json!({ "enabled": false });
    }
    let mode = if crate::config::editor().external_proxy_enabled() {
        "external"
    } else {
        "embedded"
    };
    // The proxy's own `/info` body (the client doesn't wrap it in PHP's `success` and `info`)
    let response = crate::proxy::client::proxy_info().await;
    let reachable = response.is_some();
    let info = response.unwrap_or(Value::Null);
    let hardware = &info["hardware_acceleration"];
    json!({
        "enabled": true,
        "mode": mode,
        "reachable": reachable,
        "version": info["version"],
        "python_version": info["python_version"],
        "ffmpeg_version": info["ffmpeg_version"],
        "streamlink_version": info["streamlink_version"],
        "ytdlp_version": info["ytdlp_version"],
        "hardware_acceleration": if crate::support::json::truthy(&hardware["enabled"]) {
            hardware["type"].clone()
        } else {
            Value::Null
        },
    })
}

/// Every process's command line, or `None` without `/proc`.
fn process_command_lines() -> Option<Vec<String>> {
    if !Path::new("/proc/self/cmdline").exists() {
        return None;
    }
    let mut commands = Vec::new();
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        if let Ok(raw) = std::fs::read(entry.path().join("cmdline")) {
            let command = String::from_utf8_lossy(&raw).replace('\0', " ").trim().to_owned();
            if !command.is_empty() {
                commands.push(command);
            }
        }
    }
    Some(commands)
}

fn is_running(commands: &[String], service: &str) -> bool {
    PROCESS_PATTERNS
        .iter()
        .find(|(name, _)| *name == service)
        .and_then(|(_, pattern)| Regex::new(pattern).ok())
        .is_some_and(|pattern| commands.iter().any(|command| pattern.is_match(command)))
}

/// `services()`: each supervisord service running, stopped, external or disabled, or `None`
/// outside the container (no supervisord).
fn services() -> Value {
    let Some(commands) = process_command_lines() else {
        return Value::Null;
    };
    if !is_running(&commands, "supervisord") {
        return Value::Null;
    }
    let editor = crate::config::editor();
    let database_host = crate::config::postgres_client()
        .map(|client| client.host)
        .unwrap_or_default();
    let redis_host = editor.redis_host.clone().unwrap_or_default();
    let proxy = if !crate::xtream::features::proxy_integration_enabled() {
        "unused"
    } else if editor.external_proxy_enabled() {
        "external"
    } else {
        "embedded"
    };
    let placements = [
        ("web_server", "embedded"),
        ("queue", "embedded"),
        ("http", "embedded"),
        ("websocket", "embedded"),
        ("scheduler", "embedded"),
        ("postgresql", placement(&database_host)),
        ("redis", placement(&redis_host)),
        ("m3u_proxy", proxy),
        (
            "network_broadcast",
            if editor.network_broadcast_enabled() {
                "embedded"
            } else {
                "unused"
            },
        ),
    ];
    let mut services = serde_json::Map::new();
    for (service, placement) in placements {
        let status = if is_running(&commands, service) {
            "running"
        } else if placement == "external" {
            "external"
        } else if placement == "unused" {
            "disabled"
        } else {
            "stopped"
        };
        services.insert(service.to_owned(), json!(status));
    }
    Value::Object(services)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_cpu_sets_and_formats_sizes() {
        assert_eq!(count_cpu_set("0-2,5"), 4);
        assert_eq!(count_cpu_set(""), 1);
        assert_eq!(file_size(0), "0 B");
        assert_eq!(file_size(1536), "1.5 KB");
        assert_eq!(file_size(5 * 1024 * 1024 * 1024), "5 GB");
        assert_eq!(placement("localhost"), "embedded");
        assert_eq!(placement("db.internal"), "external");
    }

    #[test]
    fn finds_the_services_supervisord_starts() {
        // docker/supervisord.conf's commands, as docker/app.sh execs them
        let commands = [
            "/usr/local/bin/m3ue-worker app:horizon".to_owned(),
            "/usr/local/bin/m3ue-worker serve --host 127.0.0.1 --port 36400".to_owned(),
            "/usr/local/bin/m3ue-worker reverb:start --host=0.0.0.0 --port=36800".to_owned(),
            "/usr/bin/python3 /opt/m3u-proxy/main.py".to_owned(),
        ];
        for service in ["queue", "http", "websocket", "m3u_proxy"] {
            assert!(is_running(&commands, service), "{service}");
        }
        assert!(!is_running(&commands, "scheduler"));
    }
}
