//! Download Queue (`App\Filament\Pages\DownloadQueue` and its `ArrQueueMonitor`): the live
//! status of every enabled Sonarr and Radarr integration's downloads, over
//! `crate::media::arr_queue`, reloaded every 10 seconds. The live items seen on the last poll
//! are kept in the session, as the component kept them in its state, so the ones that leave
//! the queue are recorded as completed.

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::session::Session;
use laravel_rust_wayfinder::Page;

use crate::http::handlers::ui::resource::toast;
use crate::media::arr_queue::{self, Orphans, QueueGroup, Reviewed};
use crate::models::User;
use crate::support::lang;
use crate::support::settings::GeneralSettings;

const SESSION_KEY: &str = "download_queue.live";

pub(super) fn routes(route: &mut Router) {
    route.get("/download-queue", index);
    route.delete("/download-queue/events/{record}", dismiss);
    route.post("/download-queue/requests/{record}/approve", approve);
    route.post("/download-queue/requests/{record}/reject", reject);
}

#[derive(Page)]
#[page("download-queue/Index")]
pub struct DownloadQueue {
    title: String,
    groups: Vec<QueueGroup>,
}

/// `canAccess()`.
pub(in crate::http::handlers::ui) fn authorize(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.has_permission("use_integrations"), 403)
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    session: Session,
) -> laravel::Result<laravel::inertia::Page> {
    authorize(&user)?;
    let timezone = GeneralSettings::load().await?.timezone();
    let previous: Orphans = session.get(SESSION_KEY).unwrap_or_default();
    let (groups, orphans) = arr_queue::load(user.id, &previous, &timezone).await?;
    session.put(SESSION_KEY, orphans);
    Ok(DownloadQueue {
        title: lang::get("Download Queue"),
        groups,
    }
    .render())
}

pub async fn dismiss(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    authorize(&user)?;
    arr_queue::dismiss(user.id, id).await?;
    Ok(Redirect::back())
}

pub async fn approve(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    authorize(&user)?;
    let timezone = GeneralSettings::load().await?.timezone();
    match arr_queue::approve(user.id, id, &timezone).await? {
        Reviewed::Done { title, server } => toast(
            "success",
            "Request Approved",
            Some(&lang::trans(
                ":title has been sent to :server.",
                &[("title", &title), ("server", &server)],
            )),
        )?,
        Reviewed::Failed(error) => toast("error", "Approval Failed", Some(&error))?,
        Reviewed::Missing => {}
    }
    Ok(Redirect::back())
}

pub async fn reject(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    authorize(&user)?;
    let timezone = GeneralSettings::load().await?.timezone();
    if let Reviewed::Done { title, .. } = arr_queue::reject(user.id, id, &timezone).await? {
        toast(
            "warning",
            "Request Rejected",
            Some(&lang::trans(
                "\":title\" request has been rejected.",
                &[("title", &title)],
            )),
        )?;
    }
    Ok(Redirect::back())
}
