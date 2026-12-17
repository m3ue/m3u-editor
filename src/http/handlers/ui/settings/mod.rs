//! Settings (the old panel's Settings cluster, for admins): each page a form over the
//! `general` settings (`GeneralSettings`), saved with Filament's `SettingsPage` notification.

mod alerts;
mod api;
mod assets;
mod backups;
mod cache;
mod copilot;
mod general;
mod integrations;
pub(crate) mod navigation;
mod proxy;
mod smtp;
mod sync;
mod tv_app;

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::validation::Sometimes;
use laravel_rust_wayfinder::Page;
use serde::Serialize;
use serde_json::Value;

use super::resource::{Action, Form, toast};
use crate::models::User;
use crate::support::settings::GeneralSettings;

/// The Settings pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/settings", index);
    route.get("/settings/general", general::show);
    route.put("/settings/general", general::update);
    route.post("/settings/general/test-websocket", general::test_websocket);
    route.get("/settings/navigation", navigation::show);
    route.put("/settings/navigation", navigation::update);
    route.post("/settings/navigation/reset", navigation::reset);
    route.get("/settings/cache", cache::show);
    route.put("/settings/cache", cache::update);
    route.get("/settings/integrations", integrations::show);
    route.put("/settings/integrations", integrations::update);
    route.post("/settings/integrations/test-tmdb", integrations::test_tmdb);
    route.post("/settings/integrations/test-mediaflow", integrations::test_mediaflow);
    route.post("/settings/integrations/test-espn", integrations::test_espn);
    route.post("/settings/integrations/test-tsdb", integrations::test_tsdb);
    route.get("/settings/proxy", proxy::show);
    route.put("/settings/proxy", proxy::update);
    route.post("/settings/proxy/test-connection", proxy::test_connection);
    route.post("/settings/proxy/api-key", proxy::api_key);
    route.post("/settings/proxy/test-resolver", proxy::test_resolver);
    route.post("/settings/proxy/clear-failed-playlists", proxy::clear_failed_playlists);
    route.post("/settings/proxy/test-webhooks", proxy::test_webhooks);
    route.get("/settings/backups", backups::show);
    route.put("/settings/backups", backups::update);
    route.get("/settings/smtp", smtp::show);
    route.put("/settings/smtp", smtp::update);
    route.post("/settings/smtp/test-email", smtp::test_email);
    route.get("/settings/sync", sync::show);
    route.put("/settings/sync", sync::update);
    route.post("/settings/sync/reset-queue", sync::reset_queue);
    route.get("/settings/ai-copilot", copilot::show);
    route.put("/settings/ai-copilot", copilot::update);
    route.get("/settings/alerts", alerts::show);
    route.put("/settings/alerts", alerts::update);
    route.post("/settings/alerts/test-discord", alerts::test_discord);
    route.post("/settings/alerts/test-slack", alerts::test_slack);
    route.post("/settings/alerts/test-telegram", alerts::test_telegram);
    route.post("/settings/alerts/test-email", alerts::test_email);
    route.get("/settings/api", api::show);
    route.put("/settings/api", api::update);
    route.get("/settings/assets", assets::show);
    route.put("/settings/assets", assets::update);
    route.post(
        "/settings/assets/clear-expired-logo-cache",
        assets::clear_expired_logo_cache,
    );
    route.post("/settings/assets/clear-logo-cache", assets::clear_logo_cache);
    route.get("/settings/tv-app", tv_app::show);
    route.put("/settings/tv-app", tv_app::update);
    route.post("/settings/tv-app/notify", tv_app::notify);
    route.post("/settings/tv-app/test-push", tv_app::test_push);
    route.post("/settings/tv-app/web-app/install", tv_app::install_web_app);
    route.post("/settings/tv-app/web-app/check", tv_app::check_web_app);
    route.post("/settings/tv-app/web-app/rollback", tv_app::rollback_web_app);
    route.post("/settings/tv-app/web-app/remove", tv_app::remove_web_app);
}

/// A Settings page: its form, and the actions in its header. `page` is its slug, which the
/// cluster's navigation marks.
#[derive(Page)]
#[page("settings/Edit")]
pub struct SettingsPage {
    title: String,
    page: String,
    form: Form,
    header_actions: Vec<Action>,
    /// The cluster's pages left out of its navigation (`shouldRegisterNavigation()`).
    hidden_pages: Vec<String>,
}

/// The hint on a field the environment sets (and locks).
const ENV_HINT: &str = "Already set by environment variable!";

/// The pages the cluster's navigation leaves out: Proxy while the proxy integration is off,
/// and Cache while cached content is turned off (`CACHED_CONTENT_ENABLED`).
fn hidden_pages() -> Vec<String> {
    let mut hidden = Vec::new();
    if !crate::xtream::features::proxy_integration_enabled() {
        hidden.push("proxy".to_owned());
    }
    if !crate::config::cached_content_enabled() {
        hidden.push("cache".to_owned());
    }
    hidden
}

/// The cluster's landing page is its first page.
async fn index(user: Authenticated<User>) -> laravel::Result<Redirect> {
    admin(&user)?;
    Ok(Redirect::to("/settings/general"))
}

/// `canAccess()`: admins only.
fn admin(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.is_admin, 403)
}

/// A setting's stored value, else the class default (`default`).
fn stored(settings: &GeneralSettings, name: &str, default: Value) -> Value {
    settings.value(name).cloned().unwrap_or(default)
}

/// The properties a save writes: those the form sent.
#[derive(Default)]
struct Changes(Vec<(String, Value)>);

impl Changes {
    /// The property `name`, when the form sent it.
    fn put<T: Serialize>(&mut self, name: &str, value: &Sometimes<T>) {
        if let Sometimes::Present(value) = value {
            self.set(name, serde_json::to_value(value).unwrap_or(Value::Null));
        }
    }

    fn set(&mut self, name: &str, value: Value) {
        self.0.push((name.to_owned(), value));
    }

    /// Writes them, and flashes the saved notification (`getSavedNotification()`).
    async fn save(self) -> laravel::Result<()> {
        GeneralSettings::save(self.0).await?;
        toast(
            "success",
            "Settings saved",
            Some("Your preferences have been saved successfully."),
        )
    }
}
