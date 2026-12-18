//! Settings > Cache (`ManageCacheSettings`): cached content downloads, their retention, and
//! the new playlists' sharing default.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::json;

use super::{Changes, SettingsPage, admin, hidden_pages, stored};
use crate::http::handlers::ui::playlists::sources::output::RETENTION_MODES;
use crate::http::handlers::ui::resource::{Action, Field, Form, FormSection, FormTab, Icon, Method, Tone};
use crate::models::User;
use crate::support::settings::GeneralSettings;

/// `canAccess()`: admins, while cached content is turned on (`CACHED_CONTENT_ENABLED`).
fn access(user: &User) -> laravel::Result<()> {
    admin(user)?;
    laravel::abort_if(!crate::config::cached_content_enabled(), 403)
}

/// `config('filesystems.disks.cache.root')`.
fn cache_root() -> String {
    crate::support::storage::disk_root("cache").map_or_else(String::new, |root| root.display().to_string())
}

pub async fn show(user: Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let settings = GeneralSettings::load().await?;

    let mut values = BTreeMap::new();
    for (name, default) in [
        ("enable_cache", json!(false)),
        ("cache_retention_mode", json!("automatic")),
        ("default_share_cache_across_playlists", json!(false)),
    ] {
        values.insert(name.to_owned(), stored(&settings, name, default));
    }

    let form = Form {
        url: "/settings/cache".into(),
        method: Method::Put,
        tabs: vec![FormTab::new(
            "cache",
            "Cache",
            vec![
                FormSection::new(
                    None,
                    vec![
                        Field::callout(
                            "volume_callout",
                            Some("Mount a volume for cached files"),
                            "Mount a volume at the cache folder, or cached files are lost whenever the container is rebuilt. Add this to your docker-compose.yml:",
                            Tone::Warning,
                        )
                        .callout_code(format!("volumes:\n  - ./cache:{}", cache_root()))
                        .visible_when("enable_cache"),
                        Field::callout(
                            "arr_callout",
                            Some("Cache through Radarr or Sonarr"),
                            "Turn on \"Use for caching\" on a Radarr or Sonarr integration to cache new titles there instead, for playlists that prefer media server sources. Cache retention does not remove those titles.",
                            Tone::Info,
                        )
                        .visible_when("enable_cache"),
                    ],
                ),
                FormSection::new(
                    Some("Cached Content"),
                    vec![
                        Field::toggle("enable_cache", "Enable cache")
                            .help("Shows the \"Cache Now\" actions and plays completed downloads. When off, playback uses the provider and existing files are kept."),
                        Field::select(
                            "cache_retention_mode",
                            "Cache retention mode",
                            RETENTION_MODES.map(|(value, label)| (value.to_owned(), label.to_owned())),
                        )
                            .help("\"Automatic\" deletes files when their content leaves the playlist. The other modes keep files until you delete them. Playlists can override this."),
                        Field::toggle(
                            "default_share_cache_across_playlists",
                            "Share cache across playlists by default",
                        )
                        .help("Default for the \"Share cache across playlists\" option on new playlists."),
                    ],
                )
                .description("Download movies and episodes with \"Cache Now\" so playback uses the local copy.")
                .columns(2),
            ],
        )],
        values,
        submit_label: "Save changes".into(),
    };

    // `CachedContentFileResource::canAccess()`: while caching is on
    let mut header_actions = Vec::new();
    if crate::proxy::cached::is_enabled(&settings) {
        header_actions.push(
            Action::visit("manage_cached_items", "Manage Cached Items", "/cached-downloads").icon(Icon::Download),
        );
    }

    Ok(SettingsPage {
        title: "Cache".into(),
        page: "cache".into(),
        form,
        header_actions,
        hidden_pages: hidden_pages(),
    }
    .render())
}

/// The page's fields, each sent unless it's hidden.
#[laravel::input]
#[validate(anyone)]
pub struct CacheForm {
    enable_cache: Sometimes<bool>,
    #[validate(one_of(["automatic", "never-expire", "manual"]), label = "Cache retention mode")]
    cache_retention_mode: Sometimes<Option<String>>,
    default_share_cache_across_playlists: Sometimes<bool>,
}

pub async fn update(user: Authenticated<User>, Valid(input): Valid<CacheForm>) -> laravel::Result<Redirect> {
    access(&user)?;
    let mut changes = Changes::default();
    changes.put("enable_cache", &input.enable_cache);
    changes.put("cache_retention_mode", &input.cache_retention_mode);
    changes.put(
        "default_share_cache_across_playlists",
        &input.default_share_cache_across_playlists,
    );
    changes.save().await?;
    Ok(Redirect::back())
}
