//! The admins' pages: Users (with impersonation) and Backup & Restore.

mod backups;
pub(super) mod users;

use laravel::http::middleware::{LimitUploads, Timeout};
use laravel::prelude::*;

/// The admins' pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/backups", backups::index);
    route.post("/backups", backups::store);
    route.delete("/backups", backups::destroy_selected);
    route.post("/backups/restore", backups::restore);
    route
        .post("/backups/upload", backups::upload)
        .middleware(LimitUploads::megabytes(1024))
        .middleware(Timeout::after(60.minutes()));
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
    route.post("/impersonate/leave", users::leave);
}
