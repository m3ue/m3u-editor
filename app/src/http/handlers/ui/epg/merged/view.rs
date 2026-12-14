//! A merged EPG's view page (`ViewMergedEpg`): Process and the downloads, its progress
//! (`ImportProgress`), its information with how many of its sources are cached, and the guide
//! viewer over the merged guide.

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel_rust_wayfinder::Page;

use super::super::epgs::media_flow_proxy;
use super::super::epgs::view::{EpgSummary, MergedSources, Viewer, summary, viewer};
use super::find;
use crate::http::handlers::ui::resource::{Action, Icon};
use crate::models::{Epg, User};
use crate::support::settings::GeneralSettings;
use crate::support::url::urlencode;

/// The page draws as an EPG's does (`epgs/Show`), with the merged EPG's information.
#[derive(Page)]
#[page("merged-epgs/Show")]
pub struct Show {
    epg: EpgSummary,
    actions: Vec<Action>,
    viewer: Viewer,
}

pub async fn show(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let epg = find(&user, id).await?;
    let settings = GeneralSettings::load().await?;
    // `sourceEpgs()`, and how many of them are cached
    let source_ids: Vec<i64> = db::table("merged_epg_epg")
        .filter(col("merged_epg_id").eq(epg.id))
        .pluck("epg_id")
        .await?;
    let cached = Epg::query()
        .filter(Epg::id.is_in(source_ids.clone()) & Epg::is_cached.eq(true))
        .count()
        .await? as i64;
    let sources = MergedSources {
        total: source_ids.len() as i64,
        cached,
    };
    Ok(Show {
        epg: summary(&epg, i64::from(epg.channel_count), Some(sources), &settings),
        actions: header_actions(&epg, &settings, &crate::http::base_url::root_url(&request)),
        viewer: viewer(&epg),
    }
    .render())
}

/// `ViewMergedEpg::getHeaderActions()`: Process, then the menu of downloads.
fn header_actions(epg: &Epg, settings: &GeneralSettings, root: &str) -> Vec<Action> {
    let mut process = Action::post(
        "process",
        "Process",
        format!("/merged-epgs/{}/process?from=view", epg.id),
    )
    .icon(Icon::RefreshCw)
    .confirm(
        "Process",
        Some("Process merged EPG now? This will regenerate the merged EPG output."),
        "Yes, process now",
    );
    process.disabled = epg.status == "processing";
    let file = format!("/epgs/{}/epg.xml", epg.uuid);
    let mut menu = vec![Action::link("download", "Download EPG", file.clone()).icon(Icon::Download)];
    if let Some((proxy, password)) = media_flow_proxy(settings) {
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
    vec![process, Action::group("actions", "Actions", menu)]
}
