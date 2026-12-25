//! Overview (`PluginsDashboard`): the installed plugins, their updates, what needs an admin's
//! attention and the latest runs.

use laravel::auth::Authenticated;
use laravel::db::col;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;

use super::installs::{PATH as INSTALLS, add_actions};
use super::{PATH as PLUGINS, access, label, tone};
use crate::http::handlers::ui::resource::{Action, Icon, Stat, Tone, toast};
use crate::models::{ExtensionPlugin, ExtensionPluginRun, PluginInstallReview, User};
use crate::plugins::{manager, official};
use laravel::lang;

pub(super) const PATH: &str = "/plugins-dashboard";

const RECENT_RUNS: u64 = 10;

/// A line of one of the page's lists, which opens `url`.
#[typescript]
#[derive(Serialize)]
pub struct PluginItem {
    title: String,
    detail: Option<String>,
    badge: Option<String>,
    tone: Tone,
    url: String,
    at: Option<String>,
}

#[derive(Page)]
#[page("plugins/Overview")]
pub struct Overview {
    actions: Vec<Action>,
    stats: Vec<Stat>,
    installed: Vec<PluginItem>,
    updates: Vec<PluginItem>,
    attention: Vec<PluginItem>,
    runs: Vec<PluginItem>,
}

/// Why an installed plugin can't run until an admin looks at it.
fn problem(plugin: &ExtensionPlugin) -> Option<&'static str> {
    if !plugin.available || plugin.integrity_status == "missing" {
        Some("Its files are missing")
    } else if plugin.validation_status != "valid" {
        Some("It doesn't pass validation")
    } else if plugin.trust_state == "blocked" {
        None
    } else if plugin.integrity_status == "changed" {
        Some("Its files changed since they were trusted")
    } else if !plugin.is_trusted() {
        Some("It's waiting to be trusted")
    } else {
        None
    }
}

fn when(at: Option<Timestamp>) -> Option<String> {
    at.map(|at| at.strftime("%b %-d, %Y %H:%M").to_string())
}

pub async fn index(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    manager::recover_stale_runs_by_config().await?;
    crate::plugins::installs::recover_interrupted().await?;
    // The plugins with files here, or whose files went missing
    let plugins = ExtensionPlugin::query()
        .filter(ExtensionPlugin::path.is_not_null())
        .filter(ExtensionPlugin::installation_status.ne("incompatible"))
        .order_by(ExtensionPlugin::name.asc())
        .get()
        .await?;
    let waiting = PluginInstallReview::query()
        .filter(PluginInstallReview::status.eq("review_ready"))
        .order_by(PluginInstallReview::id.desc())
        .get()
        .await?;
    let runs = ExtensionPluginRun::query()
        .order_by(ExtensionPluginRun::id.desc())
        .limit(RECENT_RUNS)
        .get()
        .await?;
    let named = ExtensionPlugin::query()
        .filter(col("id").is_in(runs.iter().map(|run| run.extension_plugin_id).collect::<Vec<_>>()))
        .get()
        .await?;

    let url = |plugin: &ExtensionPlugin| format!("{PLUGINS}/{}", plugin.id);
    let installed: Vec<PluginItem> = plugins
        .iter()
        .map(|plugin| PluginItem {
            title: plugin.name.clone(),
            detail: plugin.version.as_ref().map(|version| format!("v{version}")),
            badge: Some(lang::get!(if plugin.enabled { "Enabled" } else { "Disabled" })),
            tone: if plugin.enabled { Tone::Success } else { Tone::Gray },
            url: url(plugin),
            at: None,
        })
        .collect();
    let updates: Vec<PluginItem> = plugins
        .iter()
        .filter(|plugin| plugin.has_update_available())
        .map(|plugin| PluginItem {
            title: plugin.name.clone(),
            detail: plugin.version.as_ref().map(|version| format!("v{version}")),
            badge: plugin.latest_version.as_ref().map(|version| format!("v{version}")),
            tone: Tone::Info,
            url: url(plugin),
            at: None,
        })
        .collect();
    let mut attention: Vec<PluginItem> = waiting
        .iter()
        .map(|review| PluginItem {
            title: review.plugin_name.clone().unwrap_or_else(|| format!("#{}", review.id)),
            detail: Some(lang::get!("Ready to review and install")),
            badge: Some(lang::get!("Waiting for review")),
            tone: Tone::Warning,
            url: format!("{INSTALLS}/{}", review.id),
            at: when(review.created_at),
        })
        .collect();
    attention.extend(plugins.iter().filter_map(|plugin| {
        problem(plugin).map(|problem| PluginItem {
            title: plugin.name.clone(),
            detail: Some(lang::get!(problem)),
            badge: Some(lang::get!("Can't run")),
            tone: Tone::Danger,
            url: url(plugin),
            at: None,
        })
    }));
    let enabled = plugins.iter().filter(|plugin| plugin.enabled).count();
    let stats = vec![
        Stat {
            label: lang::get!("Installed"),
            value: installed.len().to_string(),
            description: lang::get!(":count enabled", count = enabled),
            icon: Icon::LayoutGrid,
        },
        Stat {
            label: lang::get!("Updates Available"),
            value: updates.len().to_string(),
            description: when(plugins.iter().filter_map(|plugin| plugin.last_update_check_at).max())
                .map(|at| lang::get!("Checked :time", time = at))
                .unwrap_or_default(),
            icon: Icon::RefreshCw,
        },
        Stat {
            label: lang::get!("Waiting for review"),
            value: waiting.len().to_string(),
            description: String::new(),
            icon: Icon::Download,
        },
        Stat {
            label: lang::get!("Needing Attention"),
            value: (attention.len() - waiting.len()).to_string(),
            description: String::new(),
            icon: Icon::TriangleAlert,
        },
    ];
    let runs = runs
        .into_iter()
        .map(|run| PluginItem {
            title: named
                .iter()
                .find(|plugin| plugin.id == run.extension_plugin_id)
                .map(|plugin| plugin.name.clone())
                .unwrap_or_default(),
            detail: Some(
                [run.action.clone().or_else(|| run.hook.clone()), run.summary.clone()]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(": "),
            ),
            badge: Some(label(&run.status)),
            tone: tone(&run.status),
            url: format!("{PLUGINS}/{}/runs/{}", run.extension_plugin_id, run.id),
            at: when(run.created_at),
        })
        .collect();
    let mut actions = add_actions();
    actions.push(
        Action::post("check-updates", "Check for updates", format!("{PATH}/check-updates")).icon(Icon::RefreshCw),
    );
    actions.push(Action::post("discover", "Discover plugins", format!("{PLUGINS}/discover")).icon(Icon::Search));
    Ok(Overview {
        actions,
        stats,
        installed,
        updates,
        attention,
        runs,
    }
    .render())
}

/// Checks every plugin's releases now.
pub async fn check_updates(Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    access(&user)?;
    let (updates, failed) = official::check_updates().await?;
    let title = lang::get!("Found :count update(s)", count = updates);
    if failed.is_empty() {
        toast("success", &title, None)?;
    } else {
        let failed = lang::get!("Couldn't check: :names", names = failed.join(", "));
        toast("warning", &title, Some(&failed))?;
    }
    Ok(Redirect::back())
}
