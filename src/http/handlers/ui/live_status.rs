//! What the app shell polls while a page is shown (`/live-status`), in one request: the sidebar's
//! counts and, for an admin with the queue indicator on, the queue's snapshot.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::prelude::*;

use super::nav_badges;
use super::tools::queue_monitor::{self, Snapshot};
use crate::models::User;
use crate::support::settings::GeneralSettings;

#[derive(serde::Serialize)]
pub(super) struct LiveStatus {
    nav_badges: BTreeMap<String, u64>,
    /// `None` unless the floating queue indicator is shown (an admin, with it on in Settings).
    queue: Option<Snapshot>,
}

pub(super) async fn show(Authenticated(user): Authenticated<User>) -> laravel::Result<Json<LiveStatus>> {
    let queue = if user.is_admin && GeneralSettings::load().await?.bool("show_queue_indicator", true) {
        Some(queue_monitor::indicator().await?)
    } else {
        None
    };
    Ok(Json(LiveStatus {
        nav_badges: nav_badges::for_user(&user).await?,
        queue,
    }))
}
