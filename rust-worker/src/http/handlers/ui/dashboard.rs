//! The dashboard: a quick overview rather than a wall of widgets. The user's content at a
//! glance, what needs attention (`NeedsAttentionWidget`, for admins), and the editor's and the
//! M3U TV app's versions (`UpdateNoticeWidget` and `M3uTvWidget`).

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::time::ToSpan;
use laravel_rust_wayfinder::{Page, typescript};
use serde::{Deserialize, Serialize};

use crate::models::User;
use crate::support::{app_time, lang, update_check, version};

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

#[derive(Page)]
#[page("Dashboard")]
pub struct Dashboard {
    stats: Vec<DashboardStat>,
    /// `None` for users who don't see it; empty when all is well.
    attention: Option<Vec<AttentionItem>>,
    editor: Option<EditorVersion>,
    tv: TvVersion,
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
        label: lang::get(label),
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

    let (attention, editor) = if user.is_admin {
        let installed = version::version();
        let latest = update_check::cached_remote_version().await;
        let update_available = !latest.is_empty() && update_check::version_compare(&installed, &latest).is_lt();
        (
            Some(attention(&user).await?),
            Some(EditorVersion {
                installed,
                latest,
                update_available,
                branch: version::branch(&version::base_path()),
                releases_url: "/release-logs".to_owned(),
            }),
        )
    } else {
        (None, None)
    };

    Ok(Dashboard {
        stats,
        attention,
        editor,
        tv: TvVersion {
            latest: update_check::remote_tv_version().await,
            download_url: version::dev_config("tv_releases_url")
                .unwrap_or_else(|| "https://github.com/m3ue/m3u-tv/releases".to_owned()),
            settings_url: user.is_admin.then(|| "/settings/tv-app".to_owned()),
        },
    }
    .render())
}

/// `NeedsAttentionWidget::getViewData()`'s rows, cached a minute per user.
async fn attention(user: &User) -> laravel::Result<Vec<AttentionItem>> {
    let user_id = user.id;
    let key = format!("rust.dashboard_attention_{user_id}");
    laravel::cache::remember(
        &key,
        1.minutes(),
        async move || {
            let timezone = app_time::timezone(None);
            let ago = |hours: i64| app_time::column(app_time::instant() - hours.hours(), &timezone);
            let mut items = Vec::new();
            let mut item = |key: &str, count: u64, label: &str, tone: &str, url: &str| {
                if count > 0 {
                    let count = i64::try_from(count).unwrap_or(i64::MAX);
                    items.push(AttentionItem {
                        key: key.to_owned(),
                        label: lang::choice(label, count, &[("count", &count)]),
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
                ":count playlist sync failed in the last 24h|:count playlist syncs failed in the last 24h",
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
                ":count DVR recording failed in the last 24h|:count DVR recordings failed in the last 24h",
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
                ":count auto-sync playlist has not synced in 48h+|:count auto-sync playlists have not synced in 48h+",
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
                ":count media request awaiting review|:count media requests awaiting review",
                "warning",
                "/media-server-integrations/download-queue",
            );
            if crate::config::editor().plugins_enabled() {
                let plugins = db::table("extension_plugins")
                    .filter(col("trust_state").eq("pending_review"))
                    .count()
                    .await?;
                item(
                    "plugins",
                    plugins,
                    ":count plugin pending trust review|:count plugins pending trust review",
                    "warning",
                    "/plugins",
                );
            }
            laravel::Result::Ok(items)
        },
    )
    .await
}
