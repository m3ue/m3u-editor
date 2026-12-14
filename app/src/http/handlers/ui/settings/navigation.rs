//! Settings > Navigation (`ManageNavigationSettings`): the sidebar's order and visibility for
//! everyone, kept in the `admin_nav_layout` setting. Sections are keyed by their title's slug and
//! entries by their link; keys the sidebar doesn't have are ignored where it's drawn.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel_rust_wayfinder::{Page, typescript};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{admin, hidden_pages};
use crate::http::handlers::ui::resource::{Action, Icon, toast};
use crate::models::User;
use crate::support::settings::GeneralSettings;

/// The order of a list of keys, and those hidden.
#[typescript]
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct NavOrder {
    #[serde(default)]
    pub order: Vec<String>,
    #[serde(default)]
    pub hidden: Vec<String>,
}

/// `admin_nav_layout`: the sections' order, then each section's entries'.
#[typescript]
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct NavLayout {
    #[serde(default)]
    pub groups: NavOrder,
    #[serde(default)]
    pub items: BTreeMap<String, NavOrder>,
}

impl NavLayout {
    /// The stored layout, or `None` for the default order with nothing hidden (also when the
    /// stored value isn't a layout).
    pub fn stored(settings: &GeneralSettings) -> Option<Self> {
        settings
            .value("admin_nav_layout")
            .and_then(|value| serde_json::from_value(value.clone()).ok())
    }
}

#[derive(Page)]
#[page("settings/Navigation")]
pub struct NavigationPage {
    title: String,
    page: String,
    layout: Option<NavLayout>,
    header_actions: Vec<Action>,
    hidden_pages: Vec<String>,
}

pub async fn show(user: Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    admin(&user)?;
    let settings = GeneralSettings::load().await?;
    Ok(NavigationPage {
        title: "Navigation".into(),
        page: "navigation".into(),
        layout: NavLayout::stored(&settings),
        header_actions: vec![
            Action::post("restore_default", "Restore Default", "/settings/navigation/reset")
                .icon(Icon::RotateCcw)
                .confirm(
                    "Restore the default navigation?",
                    Some("Puts every section and entry back in its default order, and shows them all."),
                    "Restore Default",
                ),
        ],
        hidden_pages: hidden_pages(),
    }
    .render())
}

#[laravel::input]
#[validate(anyone)]
pub struct NavigationForm {
    groups: Value,
    items: Value,
}

pub async fn update(user: Authenticated<User>, Valid(input): Valid<NavigationForm>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let Ok(layout) = serde_json::from_value::<NavLayout>(json!({ "groups": input.groups, "items": input.items }))
    else {
        laravel::validation::invalid!(groups => "The navigation layout is invalid.");
    };
    save(serde_json::to_value(layout).unwrap_or(Value::Null), "custom").await?;
    toast(
        "success",
        "Settings saved",
        Some("Your preferences have been saved successfully."),
    )?;
    Ok(Redirect::back())
}

/// Restore Default: the default order, nothing hidden.
pub async fn reset(user: Authenticated<User>) -> laravel::Result<Redirect> {
    admin(&user)?;
    save(Value::Null, "default").await?;
    toast("success", "Navigation restored to the default", None)?;
    Ok(Redirect::back())
}

async fn save(layout: Value, preset: &str) -> laravel::Result<()> {
    GeneralSettings::save(vec![
        ("admin_nav_layout".to_owned(), layout),
        ("admin_nav_active_preset".to_owned(), json!(preset)),
    ])
    .await
}
