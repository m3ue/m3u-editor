//! The pages a user can't open, shared to every page so the sidebar, its tabs, search and the
//! user menu leave them out (the panel's `canAccess()` and `shouldRegisterNavigation()`). Each
//! page is asked through its own `access()` check, so the two can't disagree; the entries
//! `adminOnly` hides in the sidebar aren't repeated here.

use laravel::db::{self, col};

use super::{account, content, devices, dvr, media, networks, playlists, plugins, proxy, tools};
use crate::models::User;
use crate::support::settings::GeneralSettings;

/// The `href`s of the pages `user` can't open, as the sidebar names them.
pub(super) async fn unavailable(user: &User, settings: &GeneralSettings) -> laravel::Result<Vec<&'static str>> {
    let mut pages = Vec::new();
    let mut hide = |hidden: bool, hrefs: &[&'static str]| {
        if hidden {
            pages.extend_from_slice(hrefs);
        }
    };

    // Media Servers (`MediaServersCluster`): the integrations a user may use
    hide(
        !user.has_permission("use_integrations"),
        &["/media-server-integrations"],
    );
    // `shouldRegisterNavigation()`: AIOStreams is on and the user has an AIOStreams server
    let aiostreams = crate::config::aiostreams_enabled()
        && db::table("media_server_integrations")
            .filter(col("user_id").eq(user.id) & col("type").eq("aiostreams"))
            .exists()
            .await?;
    hide(
        media::aio_profiles::access(user).is_err() || !aiostreams,
        &["/media-server-integrations/aiostreams-profiles"],
    );
    hide(media::arr::access(user).is_err(), &["/media-server-integrations/arr"]);
    // `shouldRegisterNavigation()`: the user has a server switched on to request from
    let requestable = db::table("arr_integrations")
        .filter(col("user_id").eq(user.id) & col("enabled").eq(true))
        .exists()
        .await?;
    hide(
        media::request_content::access(user).is_err() || !requestable,
        &["/media-server-integrations/request-content"],
    );
    hide(media::download_queue::authorize(user).is_err(), &["/download-queue"]);

    hide(
        !content::dynamic_groups::available().await?,
        &["/vod-dynamic-groups", "/series-dynamic-groups"],
    );
    hide(
        content::cached_downloads::access().await.is_err(),
        &["/cached-downloads"],
    );
    hide(playlists::sports::access(settings).is_err(), &["/sports-games"]);
    hide(
        playlists::stream_file_settings::access(user).is_err(),
        &["/stream-file-settings"],
    );
    hide(networks::access(user).is_err(), &["/networks"]);
    hide(
        dvr::recordings::access(user).is_err(),
        &["/dvr-recordings", "/dvr-recording-rules", "/browse-shows"],
    );

    hide(devices::pairing::access().await.is_err(), &["/devices/pairing"]);
    hide(
        devices::registered::access(user).await.is_err(),
        &["/devices/registered"],
    );
    hide(
        devices::profiles::access(user).await.is_err(),
        &["/devices/profiles", "/devices/home-screens"],
    );

    hide(
        proxy::monitor::authorize(user).await.is_err(),
        &["/m3u-proxy-stream-monitor"],
    );
    hide(proxy::stream_profiles::access(user).is_err(), &["/stream-profiles"]);
    hide(proxy::watch_history::access(user).await.is_err(), &["/watch-history"]);
    hide(
        proxy::watch_tracking::access(user).is_err(),
        &["/watch-history-integrations"],
    );

    hide(tools::post_processes::access(user).is_err(), &["/post-processes"]);
    hide(tools::channel_scrubbers::access(user).is_err(), &["/channel-scrubbers"]);
    hide(tools::assets::access(user).is_err(), &["/assets"]);
    hide(plugins::access(user).is_err(), &["/plugins"]);
    hide(tools::log_viewer::access(user).is_err(), &["/log-viewer"]);
    hide(tools::release_logs::access(user).is_err(), &["/release-logs"]);
    hide(
        tools::queue_monitor::access(user).is_err(),
        &["/queue-monitor/queue-monitors"],
    );
    hide(tools::system_health::access(user).is_err(), &["/system-health"]);
    hide(account::api_tokens::access(user).is_err(), &["/personal-access-tokens"]);
    Ok(pages)
}
