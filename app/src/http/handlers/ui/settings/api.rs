//! Settings > API (`ManageApiSettings`): whether the API docs are served.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::json;

use super::{Changes, SettingsPage, admin, hidden_pages, stored};
use crate::http::handlers::ui::resource::{Action, Field, Form, FormSection, FormTab, Icon, Method};
use crate::models::User;
use crate::support::settings::GeneralSettings;

pub async fn show(user: Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    admin(&user)?;
    let settings = GeneralSettings::load().await?;
    let values = BTreeMap::from([(
        "show_api_docs".to_owned(),
        stored(&settings, "show_api_docs", json!(false)),
    )]);
    let form = Form {
        url: "/settings/api".into(),
        method: Method::Put,
        tabs: vec![FormTab::new(
            "api",
            "API",
            vec![FormSection::new(
                Some("API Settings"),
                vec![Field::toggle("show_api_docs", "Allow access to API docs").help(
                    "Serves the API docs at /docs/api. When off, the docs return 403. The API works either way.",
                )],
            )],
        )],
        values,
        submit_label: "Save changes".into(),
    };
    Ok(SettingsPage {
        title: "API".into(),
        page: "api".into(),
        form,
        header_actions: vec![
            Action::visit("manage_api_keys", "Manage API Tokens", "/personal-access-tokens").icon(Icon::KeyRound),
            Action::link("view_api_docs", "API Docs", "/docs/api").icon(Icon::ExternalLink),
        ],
        hidden_pages: hidden_pages(),
    }
    .render())
}

#[laravel::input]
#[validate(anyone)]
pub struct ApiForm {
    show_api_docs: Sometimes<bool>,
}

pub async fn update(user: Authenticated<User>, Valid(input): Valid<ApiForm>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let mut changes = Changes::default();
    changes.put("show_api_docs", &input.show_api_docs);
    changes.save().await?;
    Ok(Redirect::back())
}
