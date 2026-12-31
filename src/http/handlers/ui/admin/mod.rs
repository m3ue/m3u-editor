//! The admins' pages: Users (with impersonation) and Backup & Restore.

mod backups;
pub(crate) mod users;

use super::gate::{admins, any_user};
use super::uploads;
use laravel::http::middleware::LimitUploads;
use laravel::prelude::*;

use crate::http::access::OpenTo;

/// The admins' pages.
pub(super) fn routes(route: &mut Router, upload_limit: LimitUploads) {
    route.open_to(admins()).group(|route| {
        route.get("/backups", backups::index);
        route.post("/backups", backups::store);
        route.delete("/backups", backups::destroy_selected);
        route.post("/backups/restore", backups::restore);
        route
            .post("/backups/upload", backups::upload)
            .middleware(upload_limit)
            .middleware(uploads::timeout());
        route.get("/backups/{disk}/{path}/download", backups::download);
        route.delete("/backups/{disk}/{path}", backups::destroy);
        route.get("/users", users::index);
        route.post("/users", users::store);
        route.delete("/users", users::destroy_selected);
        route.post("/users/notify", users::notify_selected);
        route.post("/users/notify-all", users::notify_all);
        route.put("/users/{record}", users::update);
        route.delete("/users/{record}", users::destroy);
        route.post("/users/{record}/notify", users::notify);
        route.post("/users/{record}/impersonate", users::impersonate);
    });
    // The user an admin is signed in as
    route.post("/impersonate/leave", users::leave).open_to(any_user());
}
