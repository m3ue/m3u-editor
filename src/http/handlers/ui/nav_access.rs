//! The pages a user can't open, shared to every page so the sidebar, its tabs, search and the
//! user menu leave them out (the panel's `canAccess()` and `shouldRegisterNavigation()`). Each
//! page is asked through its section's check (`gate::Section`), the one its routes sit behind,
//! so the two can't disagree; the entries `adminOnly` hides in the sidebar aren't repeated here.

use laravel::db::{self, col};

use super::content;
use super::gate::Section;
use crate::models::User;

/// The `href`s of the pages `user` can't open, as the sidebar names them.
pub(super) async fn unavailable(user: &User) -> laravel::Result<Vec<&'static str>> {
    let mut pages = Vec::new();
    for (section, hrefs) in SECTIONS {
        if !section.allows(user).await {
            pages.extend_from_slice(hrefs);
        }
    }

    // `shouldRegisterNavigation()`: AIOStreams is on and the user has an AIOStreams server
    let aiostreams = crate::config::aiostreams_enabled()
        && db::table("media_server_integrations")
            .filter(col("user_id").eq(user.id) & col("type").eq("aiostreams"))
            .exists()
            .await?;
    if !aiostreams {
        pages.push("/media-server-integrations/aiostreams-profiles");
    }
    // `shouldRegisterNavigation()`: the user has a server switched on to request from
    let requestable = db::table("arr_integrations")
        .filter(col("user_id").eq(user.id) & col("enabled").eq(true))
        .exists()
        .await?;
    if !requestable {
        pages.push("/media-server-integrations/request-content");
    }
    // `shouldRegisterNavigation()` only: the pages stay open (`canAccess()` is true)
    if !content::dynamic_groups::available().await? {
        pages.extend_from_slice(&["/vod-dynamic-groups", "/series-dynamic-groups"]);
    }
    pages.sort_unstable();
    pages.dedup();
    Ok(pages)
}

/// Each section's pages, as the sidebar names them.
const SECTIONS: [(Section, &[&str]); 26] = [
    (Section::MediaServers, &["/media-server-integrations"]),
    (
        Section::AioProfiles,
        &["/media-server-integrations/aiostreams-profiles"],
    ),
    (Section::Arr, &["/media-server-integrations/arr"]),
    (Section::RequestContent, &["/media-server-integrations/request-content"]),
    (Section::DownloadQueue, &["/download-queue"]),
    (Section::CachedDownloads, &["/cached-downloads"]),
    (Section::Sports, &["/sports-games"]),
    (Section::StreamFileSettings, &["/stream-file-settings"]),
    (Section::Networks, &["/networks"]),
    (
        Section::Dvr,
        &["/dvr-recordings", "/dvr-recording-rules", "/browse-shows"],
    ),
    (Section::DevicePairing, &["/devices/pairing"]),
    (Section::RegisteredDevices, &["/devices/registered"]),
    (Section::DeviceProfiles, &["/devices/profiles", "/devices/home-screens"]),
    (Section::StreamMonitor, &["/m3u-proxy-stream-monitor"]),
    (Section::StreamProfiles, &["/stream-profiles"]),
    (Section::WatchHistory, &["/watch-history"]),
    (Section::WatchTracking, &["/watch-history-integrations"]),
    (Section::PostProcesses, &["/post-processes"]),
    (Section::ChannelScrubbers, &["/channel-scrubbers"]),
    (Section::Assets, &["/assets"]),
    (Section::Plugins, &["/plugins"]),
    (Section::LogViewer, &["/log-viewer"]),
    (Section::ReleaseLogs, &["/release-logs"]),
    (Section::QueueMonitor, &["/queue-monitor/queue-monitors"]),
    (Section::SystemHealth, &["/system-health"]),
    (Section::ApiTokens, &["/personal-access-tokens"]),
];
