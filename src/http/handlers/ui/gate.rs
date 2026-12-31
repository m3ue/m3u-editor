//! The sections a user may need a permission, an admin or a switched-on feature to open (the
//! panel's `canAccess()`), checked by `gate` before any of the section's routes runs, so a route
//! added to a section can't skip its check and a refused user gets a 403 before their input is
//! validated. The sidebar asks the same checks (`nav_access`).

use laravel::auth::Auth;
use laravel::http::{Next, Request, Response, middleware};
use laravel::prelude::*;

use super::{account, content, copilot, devices, dvr, media, networks, playlists, plugins, proxy, tools};
use crate::http::access::Access;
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
    Copilot,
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
            Self::Copilot => copilot::access(user, &GeneralSettings::load().await?),
        }
    }

    pub(super) async fn allows(self, user: &User) -> bool {
        self.check(user).await.is_ok()
    }
}

/// The users a section's check lets in.
pub(super) fn gate(section: Section) -> Access {
    Access::by(for_a_section(section))
}

/// Admins only, whatever their permissions.
pub(super) fn admins() -> Access {
    Access::by(for_admins)
}

/// Every signed-in user, each over their own records.
pub(super) fn any_user() -> Access {
    Access::by(for_any_user)
}

// The routes sit behind `Authenticate`, which sends a guest to sign in: these refuse one all the
// same, so a route registered outside it isn't open

#[middleware]
async fn for_a_section(auth: Auth<User>, request: Request, next: Next, section: Section) -> laravel::Result<Response> {
    section.check(&auth.user().await?.or_abort(401)?).await?;
    Ok(next.run(request).await)
}

#[middleware]
async fn for_admins(auth: Auth<User>, request: Request, next: Next) -> laravel::Result<Response> {
    laravel::abort_unless(auth.user().await?.or_abort(401)?.is_admin, 403)?;
    Ok(next.run(request).await)
}

#[middleware]
async fn for_any_user(auth: Auth<User>, request: Request, next: Next) -> laravel::Result<Response> {
    auth.user().await?.or_abort(401)?;
    Ok(next.run(request).await)
}
