use laravel::queue::{Queueable, job};

use crate::notifications::{Notification, existing_user};
use crate::support::lang;
use crate::support::lock::RedisLock;

/// `InstallM3uTvWebApp`: installs the latest M3U TV web build in the background, then tells
/// the admin who started it how it went.
#[derive(Queueable)]
pub struct InstallM3uTvWebApp {
    pub user_id: i64,
}

#[job(name = "tv.install-web-app", tries = 1, timeout = 10.minutes())]
impl InstallM3uTvWebApp {
    async fn handle(self) -> laravel::Result<()> {
        // ShouldBeUnique: an install already under way covers this one
        let Some(lock) = RedisLock::acquire("install-m3u-tv-web", 600).await? else {
            return Ok(());
        };
        let installed = crate::tv_web_app::install_latest().await;
        lock.release().await?;
        let user = existing_user(Some(self.user_id)).await?;
        let notification = match installed {
            Ok(release) => Notification::success()
                .title(lang::trans("M3U TV web app installed", &[]))
                .body(lang::trans(
                    "Version :version is now served at /m3u-tv/.",
                    &[("version", &release.version)],
                )),
            Err(error) => {
                tracing::error!("M3U TV web app install failed: {error}");
                Notification::danger()
                    .title(lang::trans("M3U TV web app install failed", &[]))
                    .body(error.to_string())
            }
        };
        if let Some(user_id) = user {
            notification.send_to(user_id).await?;
        }
        Ok(())
    }
}
