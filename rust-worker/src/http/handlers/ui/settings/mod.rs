//! Settings (the old panel's Settings cluster, for admins): each page a form over the
//! `general` settings (`GeneralSettings`), saved with Filament's `SettingsPage` notification.

mod general;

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
