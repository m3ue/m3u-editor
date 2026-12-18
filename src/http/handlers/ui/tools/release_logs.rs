//! Release Logs (`App\Filament\Pages\ReleaseLogs`): the GitHub releases `app:update-check`
//! saves, by kind, each with its notes, and Refresh.

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::Value;

use crate::http::handlers::ui::resource::{Action, Icon, toast};
use crate::models::User;
use crate::support::{carbon, php_date_format, update_check, version};

/// The release kinds, as the filter's tabs.
const KINDS: [&str; 3] = ["master", "dev", "experimental"];

/// The page.
#[derive(Page)]
#[page("release-logs/Index")]
pub struct Index {
    actions: Vec<Action>,
    releases: Vec<Release>,
    filter: String,
    /// Each filter's release count: `all`, then the kinds.
    counts: Vec<(String, usize)>,
}

/// A release, as the page lists it.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Release {
    tag: Option<String>,
    name: String,
    url: Option<String>,
    body: String,
    /// `M j, Y`, and how long ago.
    published: Option<String>,
    published_ago: Option<String>,
    kind: String,
    is_current: bool,
}

/// `canViewReleaseLogs()`.
pub(in crate::http::handlers::ui) fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.has_permission("view_release_logs"), 403)
}

/// `loadReleases()`: a saved release with its kind (the branch its tag was published from:
/// `experimental` for alpha, `dev` for beta, else `master`) and whether it's the installed
/// version.
fn release(release: &Value, current: &str, now: Timestamp) -> Release {
    let text = |key: &str| release.get(key).and_then(Value::as_str).map(str::to_owned);
    let tag = text("tag_name").or_else(|| text("name"));
    let normalized = tag.as_deref().map(|tag| tag.trim_start_matches('v'));
    let kind = normalized.map_or("master", crate::support::update_check::release_branch);
    let published = text("published_at").and_then(|at| at.parse::<Timestamp>().ok());
    Release {
        is_current: normalized == Some(current),
        name: text("name").or_else(|| text("tag_name")).unwrap_or_default(),
        url: text("html_url"),
        body: text("body").unwrap_or_default(),
        published: published.map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), "M j, Y")),
        published_ago: published.map(|at| format!("{} ago", carbon::diff_for_humans(at, now))),
        kind: kind.to_owned(),
        tag,
    }
}

/// The page's query: the filter picked.
#[laravel::query]
pub struct ReleaseQuery {
    filter: Option<String>,
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<ReleaseQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let stored = update_check::stored_releases();
    let stored = if stored.is_empty() {
        update_check::fetch_releases(update_check::PER_BRANCH_LIMIT).await
    } else {
        stored
    };
    let installed = version::version();
    let current = installed.trim_start_matches('v');
    let now = Timestamp::now();
    let all: Vec<Release> = stored.iter().map(|item| release(item, current, now)).collect();
    // The filter starts on the build's branch, as the panel's did, or on all releases for a
    // branch that isn't a kind (where the panel showed none)
    let branch = version::branch(&version::base_path()).unwrap_or_else(|| "master".to_owned());
    let filter = query
        .filter
        .filter(|filter| filter == "all" || KINDS.contains(&filter.as_str()))
        .unwrap_or_else(|| {
            if KINDS.contains(&branch.as_str()) {
                branch
            } else {
                "all".to_owned()
            }
        });
    let mut counts = vec![("all".to_owned(), all.len())];
    counts.extend(KINDS.iter().map(|kind| {
        (
            (*kind).to_owned(),
            all.iter().filter(|release| release.kind == *kind).count(),
        )
    }));
    let releases = all
        .into_iter()
        .filter(|release| filter == "all" || release.kind == filter)
        .collect();
    Ok(Index {
        actions: vec![Action::post("refresh", "Refresh", "/release-logs/refresh").icon(Icon::RefreshCw)],
        releases,
        filter,
        counts,
    }
    .render())
}

/// "Refresh": the releases fetched again from GitHub (the saved ones kept when it has none).
pub async fn refresh(Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    access(&user)?;
    update_check::fetch_releases(update_check::PER_BRANCH_LIMIT).await;
    toast("success", "Release logs refreshed", None)?;
    Ok(Redirect::back())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_release_takes_its_kind_from_its_tag_and_knows_the_installed_one() {
        let now: Timestamp = "2026-12-12T00:00:00Z".parse().unwrap();
        let dev = release(
            &json!({"tag_name": "v0.15.0-dev", "name": "", "html_url": "https://github.test/r/1", "published_at": "2026-12-10T08:00:00Z"}),
            "0.15.0-dev",
            now,
        );
        assert_eq!(dev.kind, "dev");
        assert!(dev.is_current);
        // An empty name stays empty (`??` only skips null); the page falls back to the tag
        assert_eq!(dev.name, "");
        assert_eq!(dev.published.as_deref(), Some("Dec 10, 2026"));
        assert_eq!(dev.published_ago.as_deref(), Some("1 day ago"));

        let experimental = release(
            &json!({"tag_name": "0.15.0-exp", "name": "Experimental"}),
            "0.14.0",
            now,
        );
        assert_eq!(
            (experimental.kind.as_str(), experimental.is_current),
            ("experimental", false)
        );
        assert_eq!(experimental.published, None);

        // The alpha and beta channels' tags
        let alpha = release(&json!({"tag_name": "v1.0.0-alpha.4"}), "1.0.0-alpha.4", now);
        assert_eq!((alpha.kind.as_str(), alpha.is_current), ("experimental", true));
        let beta = release(&json!({"tag_name": "v1.0.0-beta.1"}), "1.0.0-alpha.4", now);
        assert_eq!((beta.kind.as_str(), beta.is_current), ("dev", false));

        let latest = release(&json!({"tag_name": "v0.14.0", "body": "## Notes"}), "0.14.0", now);
        assert_eq!(
            (latest.kind.as_str(), latest.is_current, latest.body.as_str()),
            ("master", true, "## Notes")
        );
    }
}
