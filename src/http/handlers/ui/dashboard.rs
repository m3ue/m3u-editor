//! The dashboard: a quick overview rather than a wall of widgets. The user's content at a
//! glance, what needs attention (`NeedsAttentionWidget`, for admins), the editor's, the
//! m3u-proxy's (admins) and the M3U TV app's versions (`UpdateNoticeWidget` and `M3uTvWidget`),
//! with charts of the last 90 days: the user's watch time, their sources' syncs and their most
//! watched titles.

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::time::ToSpan;
use laravel_rust_wayfinder::{Deferred, Page, typescript};
use serde::{Deserialize, Serialize};

use crate::models::User;
use crate::support::update_check::{self, App};
use crate::support::{app_time, version};
use laravel::lang;

/// One of the user's counts, linking to its list.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct DashboardStat {
    /// Which count, for its icon: `sources`, `live`, `vod`, `series` or `epgs`.
    key: String,
    label: String,
    value: u64,
    url: String,
}

/// Something worth a look, linking to where it's handled.
#[typescript]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AttentionItem {
    /// For its icon: `syncs`, `recordings`, `stale`, `requests` or `plugins`.
    key: String,
    label: String,
    /// `danger` or `warning`.
    tone: String,
    url: String,
}

/// The editor's version, and the newest published for its branch (admins only).
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct EditorVersion {
    installed: String,
    /// Empty when GitHub couldn't be read.
    latest: String,
    update_available: bool,
    branch: Option<String>,
    releases_url: String,
    docs_url: String,
}

/// The m3u-proxy: whether it answers, its version and the newest published, and what it's
/// streaming now (admins only, while the proxy integration is on).
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct ProxyStatus {
    online: bool,
    /// `external` for a proxy of its own container, else `embedded`.
    mode: String,
    /// `None` while it doesn't answer.
    installed: Option<String>,
    /// Empty when GitHub couldn't be read.
    latest: String,
    /// Only for an external proxy: the embedded one updates with the editor.
    update_available: bool,
    active_streams: Option<u64>,
    active_clients: Option<u64>,
    uptime_seconds: Option<u64>,
    monitor_url: String,
    settings_url: String,
}

/// The M3U TV app's newest version, and where to get it.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct TvVersion {
    /// Empty when GitHub couldn't be read.
    latest: String,
    download_url: String,
    /// Settings > M3U TV, for admins.
    settings_url: Option<String>,
}

/// The apps' cards, as the page has them.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct DashboardApps {
    editor: Option<EditorVersion>,
    proxy: Option<ProxyStatus>,
    tv: TvVersion,
}

/// Whether the newest versions are read from GitHub, or only from the cache.
#[derive(Clone, Copy)]
enum Latest {
    Cached,
    Fetched,
}

impl Latest {
    async fn of(self, app: App) -> String {
        match self {
            Latest::Cached => app.cached_version().await.unwrap_or_default(),
            Latest::Fetched => app.latest_version().await,
        }
    }
}

/// A day's watch time, in minutes, by what was watched.
#[typescript]
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WatchDay {
    /// `YYYY-MM-DD`, in the app's timezone.
    date: String,
    live: i64,
    vod: i64,
    episode: i64,
}

/// A day's source syncs, by how they ended.
#[typescript]
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SyncDay {
    /// `YYYY-MM-DD`, in the app's timezone.
    date: String,
    completed: i64,
    failed: i64,
}

/// One of the most watched titles of the last 30 days, in minutes.
#[typescript]
#[derive(Clone, Debug, Serialize, Deserialize, db::FromRow)]
pub struct TopTitle {
    title: String,
    /// `live`, `vod` or `episode`.
    content_type: String,
    minutes: i64,
}

/// The dashboard's charts: the last 90 days, a row a day, oldest first.
#[typescript]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DashboardCharts {
    /// Watch History, while the proxy records it and the user may see it; without it the
    /// watch charts aren't drawn.
    watch_history_url: Option<String>,
    watch: Vec<WatchDay>,
    syncs: Vec<SyncDay>,
    top_titles: Vec<TopTitle>,
}

#[derive(Page)]
#[page("Dashboard")]
pub struct Dashboard {
    stats: Vec<DashboardStat>,
    charts: DashboardCharts,
    /// `None` for users who don't see it; empty when all is well.
    attention: Option<Vec<AttentionItem>>,
    /// The apps with the newest versions already known, so the page never waits for GitHub.
    apps: DashboardApps,
    /// The same, once the versions that weren't known have been looked up.
    checked_apps: Deferred<DashboardApps>,
}

#[laravel::auth::page(home)]
pub async fn show(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    let count = async |table: &str, vod: Option<bool>| -> laravel::Result<u64> {
        let mut query = db::table(table).filter(col("user_id").eq(user.id));
        if let Some(vod) = vod {
            query = query.filter(col("is_vod").eq(vod) & col("is_aio_failover_clone").eq(false));
        }
        query.count().await
    };
    let stat = |key: &str, label: &str, value: u64, url: &str| DashboardStat {
        key: key.to_owned(),
        label: lang::get!(label),
        value,
        url: url.to_owned(),
    };
    let stats = vec![
        stat("sources", "Sources", count("playlists", None).await?, "/playlists"),
        stat(
            "live",
            "Live Channels",
            count("channels", Some(false)).await?,
            "/channels",
        ),
        stat("vod", "VOD", count("channels", Some(true)).await?, "/vods"),
        stat("series", "Series", count("series", None).await?, "/series"),
        stat("epgs", "EPGs", count("epgs", None).await?, "/epgs"),
    ];

    let attention = if user.is_admin {
        Some(attention(&user).await?)
    } else {
        None
    };
    let is_admin = user.is_admin;

    Ok(Dashboard {
        stats,
        charts: DashboardCharts {
            watch_history_url: (user.can_use_proxy()
                && crate::support::settings::GeneralSettings::load()
                    .await?
                    .bool("proxy_track_watch_history", false))
            .then(|| "/watch-history".to_owned()),
            ..charts(&user).await?
        },
        attention,
        apps: apps(is_admin, Latest::Cached).await,
        checked_apps: Deferred::new(async move || Ok(apps(is_admin, Latest::Fetched).await)),
    }
    .render())
}

/// The apps' cards: the editor's and (while its integration is on) the proxy's for admins, and
/// M3U TV's.
async fn apps(is_admin: bool, latest: Latest) -> DashboardApps {
    let editor = async {
        if !is_admin {
            return None;
        }
        let installed = version::version();
        let latest = latest.of(App::Editor).await;
        let update_available = !latest.is_empty() && update_check::version_compare(&installed, &latest).is_lt();
        Some(EditorVersion {
            installed,
            latest,
            update_available,
            branch: version::branch(&version::base_path()),
            releases_url: "/release-logs".to_owned(),
            docs_url: version::editor().docs_url.clone(),
        })
    };
    let proxy = async {
        if is_admin && crate::xtream::features::proxy_integration_enabled() {
            Some(proxy_status(latest).await)
        } else {
            None
        }
    };
    let (editor, proxy, tv) = laravel::task::join!(editor, proxy, latest.of(App::Tv));
    DashboardApps {
        editor,
        proxy,
        tv: TvVersion {
            latest: tv,
            download_url: version::editor().tv_releases_url.clone(),
            settings_url: is_admin.then(|| "/settings/tv-app".to_owned()),
        },
    }
}

/// The proxy card's state on its own, which the card polls so its streams and clients stay
/// current (admins only, while the proxy integration is on).
pub async fn proxy(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::http::Json<ProxyStatus>> {
    laravel::abort_if(
        !user.is_admin || !crate::xtream::features::proxy_integration_enabled(),
        404,
    )?;
    Ok(laravel::http::Json(proxy_status(Latest::Fetched).await))
}

/// The proxy card's state: its `/health`, and the latest version on GitHub.
async fn proxy_status(latest: Latest) -> ProxyStatus {
    let external = crate::config::editor().external_proxy_enabled();
    let (health, latest) = laravel::task::join!(crate::proxy::client::health(), latest.of(App::Proxy));
    let number = |key: &str| {
        health
            .as_ref()
            .and_then(|health| health.get(key))
            .and_then(serde_json::Value::as_u64)
    };
    let installed = health
        .as_ref()
        .and_then(|health| health.get("version"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let update_available = external
        && !latest.is_empty()
        && installed
            .as_deref()
            .is_some_and(|installed| update_check::version_compare(installed, &latest).is_lt());
    ProxyStatus {
        online: health.is_some(),
        mode: if external { "external" } else { "embedded" }.to_owned(),
        installed,
        latest,
        update_available,
        active_streams: number("active_streams"),
        active_clients: number("active_clients"),
        uptime_seconds: number("uptime_seconds"),
        monitor_url: "/m3u-proxy-stream-monitor".to_owned(),
        settings_url: "/settings/proxy".to_owned(),
    }
}

/// How many days the charts cover.
const CHART_DAYS: i64 = 90;

#[derive(db::FromRow)]
struct DayTotal {
    day: String,
    kind: String,
    total: i64,
}

/// The charts' rows, cached a minute per user. Days with nothing are zeros, so each chart's line
/// runs the whole range.
async fn charts(user: &User) -> laravel::Result<DashboardCharts> {
    let user_id = user.id;
    let key = format!("rust.dashboard_charts_{user_id}");
    laravel::cache::remember(&key, 1.minutes(), async move || {
        let timezone = app_time::timezone(None);
        let now = app_time::instant();
        let today = now.to_zoned_datetime(timezone.clone()).date();
        let days: Vec<String> = (0..CHART_DAYS)
            .rev()
            .filter_map(|ago| today.checked_sub(ago.days()).ok())
            .map(|day| day.to_string())
            .collect();
        let since = app_time::column(now - (CHART_DAYS * 24).hours(), &timezone);

        // Grouped by the day of a `timestamp(0)` column (the app's wall clock), which the
        // builder can't express. A session still playing counts up to when it was last seen.
        let watched: Vec<DayTotal> = db::table("stream_watch_sessions")
            .select([
                db::raw!("to_char(started_at, 'YYYY-MM-DD')").alias("day"),
                db::raw!("content_type::text").alias("kind"),
                db::raw!(
                    "(COALESCE(SUM(COALESCE(duration_seconds, EXTRACT(EPOCH FROM (COALESCE(ended_at, last_seen_at, started_at) - started_at))::integer)), 0) / 60)::bigint"
                )
                .alias("total"),
            ])
            .filter(col("user_id").eq(user_id) & col("started_at").ge(since))
            .group_by([db::raw!("1"), db::raw!("2")])
            .get()
            .await?;
        let synced: Vec<DayTotal> = db::table("sync_runs")
            .select([
                db::raw!("to_char(created_at, 'YYYY-MM-DD')").alias("day"),
                db::raw!("status::text").alias("kind"),
                db::raw!("COUNT(*)::bigint").alias("total"),
            ])
            .filter(
                col("user_id").eq(user_id)
                    & col("created_at").ge(since)
                    & col("status").is_in(["completed", "failed"]),
            )
            .group_by([db::raw!("1"), db::raw!("2")])
            .get()
            .await?;
        let total = |rows: &[DayTotal], day: &str, kind: &str| {
            rows.iter()
                .filter(|row| row.day == day && row.kind == kind)
                .map(|row| row.total)
                .sum::<i64>()
        };
        let watch = days
            .iter()
            .map(|day| WatchDay {
                date: day.clone(),
                live: total(&watched, day, "live"),
                vod: total(&watched, day, "vod"),
                episode: total(&watched, day, "episode"),
            })
            .collect();
        let syncs = days
            .iter()
            .map(|day| SyncDay {
                date: day.clone(),
                completed: total(&synced, day, "completed"),
                failed: total(&synced, day, "failed"),
            })
            .collect();

        let month = app_time::column(now - (30 * 24).hours(), &timezone);
        let top_titles: Vec<TopTitle> = db::table("stream_watch_sessions")
            .select([
                db::raw!("title::text").alias("title"),
                db::raw!("MIN(content_type)::text").alias("content_type"),
                db::raw!(
                    "(COALESCE(SUM(COALESCE(duration_seconds, EXTRACT(EPOCH FROM (COALESCE(ended_at, last_seen_at, started_at) - started_at))::integer)), 0) / 60)::bigint"
                )
                .alias("minutes"),
            ])
            .filter(col("user_id").eq(user_id) & col("started_at").ge(month) & col("title").is_not_null())
            .group_by(["title"])
            .order_by(db::raw!("3").desc())
            .limit(5)
            .get()
            .await?;
        let top_titles = top_titles.into_iter().filter(|title| title.minutes > 0).collect();

        laravel::Result::Ok(DashboardCharts { watch_history_url: None, watch, syncs, top_titles })
    })
    .await
}

/// `NeedsAttentionWidget::getViewData()`'s rows, cached a minute per user.
async fn attention(user: &User) -> laravel::Result<Vec<AttentionItem>> {
    let user_id = user.id;
    let key = format!("rust.dashboard_attention_{user_id}");
    laravel::cache::remember(&key, 1.minutes(), async move || {
        let timezone = app_time::timezone(None);
        let ago = |hours: i64| app_time::column(app_time::instant() - hours.hours(), &timezone);
        let mut items = Vec::new();
        // `label` is the English singular and plural, `lang::choice!`'s
        let mut item = |key: &str, count: u64, label: (&str, &str), tone: &str, url: &str| {
            if count > 0 {
                let count = i64::try_from(count).unwrap_or(i64::MAX);
                items.push(AttentionItem {
                    key: key.to_owned(),
                    label: lang::choice!(count, label.0, label.1),
                    tone: tone.to_owned(),
                    url: url.to_owned(),
                });
            }
        };

        let failed_syncs = db::table("sync_runs")
            .filter(col("user_id").eq(user_id) & col("status").eq("failed") & col("created_at").ge(ago(24)))
            .count()
            .await?;
        item(
            "syncs",
            failed_syncs,
            (
                ":count source sync failed in the last 24h",
                ":count source syncs failed in the last 24h",
            ),
            "danger",
            "/playlists",
        );
        let failed_recordings = db::table("dvr_recordings")
            .filter(col("user_id").eq(user_id) & col("status").eq("failed") & col("updated_at").ge(ago(24)))
            .count()
            .await?;
        item(
            "recordings",
            failed_recordings,
            (
                ":count DVR recording failed in the last 24h",
                ":count DVR recordings failed in the last 24h",
            ),
            "danger",
            "/dvr-recordings",
        );
        let stale = db::table("playlists")
            .filter(
                col("user_id").eq(user_id)
                    & col("auto_sync").eq(true)
                    & (col("synced").is_null() | col("synced").lt(ago(48))),
            )
            .count()
            .await?;
        item(
            "stale",
            stale,
            (
                ":count auto-sync source has not synced in 48h+",
                ":count auto-sync sources have not synced in 48h+",
            ),
            "warning",
            "/playlists",
        );
        let requests = db::table("media_requests")
            .filter(col("status").eq("pending"))
            .count()
            .await?;
        item(
            "requests",
            requests,
            (
                ":count media request awaiting review",
                ":count media requests awaiting review",
            ),
            "warning",
            "/media-server-integrations/download-queue",
        );
        if crate::config::editor().plugins_enabled() {
            // Only an installed plugin can be reviewed: an official plugin not installed yet
            // and one built for another plugin API wait on review too, with nothing to trust.
            let plugins = db::table("extension_plugins")
                .filter(col("trust_state").eq("pending_review") & col("installation_status").eq("installed"))
                .count()
                .await?;
            item(
                "plugins",
                plugins,
                (
                    ":count plugin pending trust review",
                    ":count plugins pending trust review",
                ),
                "warning",
                "/plugins",
            );
        }
        laravel::Result::Ok(items)
    })
    .await
}
