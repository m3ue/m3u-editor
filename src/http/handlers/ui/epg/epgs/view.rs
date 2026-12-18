//! An EPG's view page (`ViewEpg`): its header actions, its sync and cache progress
//! (`ImportProgress`), its information and the guide viewer (`EpgViewer`), which reads the
//! guide from `/api/epg/{uuid}/data` and edits an EPG channel's overrides.

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::Value;

use crate::http::handlers::ui::resource::list::status_label;
use crate::http::handlers::ui::resource::{Action, Icon};
use crate::models::{Epg, User};
use crate::support::settings::GeneralSettings;
use crate::support::url::urlencode;
use crate::support::{app_time, carbon};

#[derive(Page)]
#[page("epgs/Show")]
pub struct Show {
    epg: EpgSummary,
    actions: Vec<Action>,
    viewer: Viewer,
}

/// The EPG's information and progress.
#[typescript]
#[derive(Serialize)]
pub struct EpgSummary {
    id: i64,
    name: String,
    status: String,
    /// "3 hours ago", or none before its first sync.
    synced: Option<String>,
    is_cached: bool,
    channel_count: i64,
    programme_count: i64,
    /// `cached_epg_meta`: the cached programmes' date range and the cache's version.
    cache_meta: Vec<(String, Option<String>)>,
    /// Pending or processing.
    processing: bool,
    progress: f64,
    /// A SchedulesDirect EPG's import progress.
    sd_progress: Option<f64>,
    cache_progress: f64,
    /// A merged EPG's sources.
    sources: Option<MergedSources>,
}

/// How many of a merged EPG's source EPGs there are, and how many are cached.
#[typescript]
#[derive(Serialize)]
pub struct MergedSources {
    pub(in crate::http::handlers::ui::epg) total: i64,
    pub(in crate::http::handlers::ui::epg) cached: i64,
}

/// What the guide viewer reads, and whether it edits.
#[typescript]
#[derive(Serialize)]
pub struct Viewer {
    api_url: String,
    groups_api_url: Option<String>,
    /// Where an EPG channel's overrides are read (`{id}` filled in) and saved.
    channel_url: Option<String>,
}

pub async fn show(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let epg = Epg::query()
        .filter(Epg::id.eq(id) & Epg::user_id.eq(user.id) & Epg::is_merged.eq(false))
        .first()
        .await?
        .or_abort(404)?;
    let settings = GeneralSettings::load().await?;
    let channel_count = laravel::db::table("epg_channels")
        .filter(laravel::db::col("epg_id").eq(epg.id))
        .count()
        .await? as i64;
    Ok(Show {
        epg: summary(&epg, channel_count, None, &settings),
        actions: header_actions(&epg, &settings, &crate::http::base_url::root_url(&request)),
        viewer: viewer(&epg),
    }
    .render())
}

/// The guide viewer over the EPG's guide, editing its channels.
pub(in crate::http::handlers::ui::epg) fn viewer(epg: &Epg) -> Viewer {
    Viewer {
        api_url: format!("/api/epg/{}/data", epg.uuid),
        groups_api_url: None,
        channel_url: Some("/epg-channels/{id}".to_owned()),
    }
}

/// The EPG's information (`ViewEpg::infolist()`, and `ViewMergedEpg`'s with its `sources`) and
/// progress (`ImportProgress`).
pub(in crate::http::handlers::ui::epg) fn summary(
    epg: &Epg,
    channel_count: i64,
    sources: Option<MergedSources>,
    settings: &GeneralSettings,
) -> EpgSummary {
    let meta = epg.cache_meta.clone().unwrap_or(Value::Null);
    let is_cached = epg.is_cached.unwrap_or(false);
    let text = |value: Option<&Value>| match value {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(other) => Some(other.to_string()),
    };
    // `getCachedEpgMetaAttribute()`
    let range = meta.get("programme_date_range");
    let cache_meta = if is_cached && meta.is_object() && meta.as_object().is_some_and(|map| !map.is_empty()) {
        vec![
            (
                "min_date".to_owned(),
                text(range.and_then(|range| range.get("min_date"))),
            ),
            (
                "max_date".to_owned(),
                text(range.and_then(|range| range.get("max_date"))),
            ),
            ("version".to_owned(), text(meta.get("cache_version"))),
        ]
    } else {
        vec![
            ("min_date".to_owned(), None),
            ("max_date".to_owned(), None),
            ("version".to_owned(), None),
        ]
    };
    let programme_count = if epg.programme_count != 0 {
        i64::from(epg.programme_count)
    } else {
        meta.get("total_programmes").and_then(Value::as_i64).unwrap_or(0)
    };
    let timezone = app_time::timezone(Some(&settings.timezone_name()));
    let round = |value: f64| (value * 100.0).round() / 100.0;
    EpgSummary {
        id: epg.id,
        name: epg.name.clone(),
        status: status_label(&epg.status),
        synced: epg.synced.map(|at| {
            // The column holds the editor's wall clock, which reads back as UTC
            let at = app_time::from_wall_clock(at, &timezone);
            format!("{} ago", carbon::diff_for_humans(at, Timestamp::now()))
        }),
        is_cached,
        channel_count,
        programme_count,
        cache_meta,
        processing: matches!(epg.status.as_str(), "processing" | "pending"),
        progress: round(epg.progress),
        sd_progress: (epg.source_type.as_deref() == Some("schedules_direct")).then(|| round(epg.sd_progress)),
        cache_progress: round(epg.cache_progress),
        sources,
    }
}

/// `ViewEpg::getHeaderActions()`: the SchedulesDirect actions, Process, then the menu of
/// Generate Cache and the downloads.
fn header_actions(epg: &Epg, settings: &GeneralSettings, root: &str) -> Vec<Action> {
    let path = format!("/epgs/{}", epg.id);
    let processing = epg.status == "processing";
    let mut actions = super::form::sd_actions(epg);
    if !epg.is_schedules_direct_disabled() {
        let mut process = Action::post("process", "Process", format!("{path}/process?from=view"))
            .icon(Icon::RefreshCw)
            .confirm(
                "Process",
                Some("Process EPG now? This will reload the EPG data from the source."),
                "Yes, refresh now",
            );
        process.disabled = processing;
        actions.push(process);
    }
    let file = format!("/epgs/{}/epg.xml", epg.uuid);
    let mut cache = Action::post("cache", "Generate Cache", format!("{path}/cache"))
        .icon(Icon::Shrink)
        .confirm(
            "Generate Cache",
            Some("Generate EPG Cache now? This will create a cache for the EPG data."),
            "Yes, generate cache now",
        );
    cache.disabled = processing;
    let mut menu = vec![
        cache,
        Action::link("download", "Download EPG", file.clone()).icon(Icon::Download),
    ];
    if let Some((proxy, password)) = super::media_flow_proxy(settings) {
        let file = urlencode(&format!("{root}{file}"));
        menu.push(
            Action::link(
                "mediaflow",
                "MediaFlow Proxy EPG",
                format!("{proxy}/proxy/epg?d={file}&api_password={password}"),
            )
            .icon(Icon::Download),
        );
    }
    actions.push(Action::group("actions", "Actions", menu));
    actions
}
