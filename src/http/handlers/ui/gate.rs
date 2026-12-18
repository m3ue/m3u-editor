//! The sections a user may need a permission, an admin or a switched-on feature to open (the
//! panel's `canAccess()`), checked by `gate` before any of the section's routes runs, so a route
//! added to a section can't skip its check and a refused user gets a 403 before their input is
//! validated. The sidebar asks the same checks (`nav_access`).

use laravel::auth::Auth;
use laravel::http::{Next, Request, Response, middleware};

use super::{account, content, devices, dvr, media, networks, playlists, plugins, proxy, tools};
use crate::models::User;
use crate::support::settings::GeneralSettings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Section {
    /// `MediaServerIntegrationResource::canAccess()`.
    MediaServers,
    AioProfiles,
    Arr,
    RequestContent,
    DownloadQueue,
    CachedDownloads,
    Sports,
    StreamFileSettings,
    Networks,
    Dvr,
    DevicePairing,
    RegisteredDevices,
    DeviceProfiles,
    StreamMonitor,
    StreamProfiles,
    WatchHistory,
    WatchTracking,
    PostProcesses,
    ChannelScrubbers,
    Assets,
    Plugins,
    LogViewer,
    ReleaseLogs,
    QueueMonitor,
    SystemHealth,
    ApiTokens,
}

impl Section {
    /// The section's own check: a 403 when `user` may not open it.
    pub(super) async fn check(self, user: &User) -> laravel::Result<()> {
        match self {
            Self::MediaServers => laravel::abort_if(!user.has_permission("use_integrations"), 403),
            Self::AioProfiles => media::aio_profiles::access(user),
            Self::Arr => media::arr::access(user),
            Self::RequestContent => media::request_content::access(user),
            Self::DownloadQueue => media::download_queue::authorize(user),
            Self::CachedDownloads => content::cached_downloads::access().await.map(drop),
            Self::Sports => playlists::sports::access(&GeneralSettings::load().await?),
            Self::StreamFileSettings => playlists::stream_file_settings::access(user),
            Self::Networks => networks::access(user),
            Self::Dvr => dvr::recordings::access(user),
            Self::DevicePairing => devices::pairing::access().await,
            Self::RegisteredDevices => devices::registered::access(user).await.map(drop),
            Self::DeviceProfiles => devices::profiles::access(user).await,
            Self::StreamMonitor => proxy::monitor::authorize(user).await,
            Self::StreamProfiles => proxy::stream_profiles::access(user),
            Self::WatchHistory => proxy::watch_history::access(user).await.map(drop),
            Self::WatchTracking => proxy::watch_tracking::access(user),
            Self::PostProcesses => tools::post_processes::access(user),
            Self::ChannelScrubbers => tools::channel_scrubbers::access(user),
            Self::Assets => tools::assets::access(user),
            Self::Plugins => plugins::access(user),
            Self::LogViewer => tools::log_viewer::access(user),
            Self::ReleaseLogs => tools::release_logs::access(user),
            Self::QueueMonitor => tools::queue_monitor::access(user),
            Self::SystemHealth => tools::system_health::access(user),
            Self::ApiTokens => account::api_tokens::access(user),
        }
    }

    pub(super) async fn allows(self, user: &User) -> bool {
        self.check(user).await.is_ok()
    }
}

/// Refuses a section's routes to a user its check refuses. Guests pass through to
/// `Authenticate`, which the sections sit behind.
#[middleware]
pub(super) async fn gate(
    auth: Auth<User>,
    request: Request,
    next: Next,
    section: Section,
) -> laravel::Result<Response> {
    if let Some(user) = auth.user().await? {
        section.check(&user).await?;
    }
    Ok(next.run(request).await)
}
