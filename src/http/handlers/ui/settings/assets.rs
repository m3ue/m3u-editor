//! Settings > Assets (`ManageAssetSettings`): the logo cache and repository, image
//! optimization's sizes, and the placeholder images.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::http::UploadedFile;
use laravel::prelude::*;
use laravel::validation::{Field as InputField, Message, RuleError, Sometimes, ValidationRule};
use serde_json::{Value, json};

use super::{Changes, ENV_HINT, SettingsPage, admin, hidden_pages, stored};
use crate::http::handlers::ui::resource::{
    Action, Field, FieldAction, Form, FormSection, FormTab, Icon, Method, Variant, toast,
};
use crate::media::logo_cache::{self, ImageProfile};
use crate::models::User;
use crate::support::settings::GeneralSettings;

/// Where uploaded placeholders go on the `public` disk.
const PLACEHOLDER_DIRECTORY: &str = "assets/placeholders";

/// The placeholder images: setting, label, tooltip, recommended size and default image.
const PLACEHOLDERS: [(&str, &str, &str, &str, &str); 3] = [
    (
        "logo_placeholder_url",
        "Logo placeholder",
        "Used when a channel logo is missing. Clear to use the default placeholder.",
        "300x300px",
        "/placeholder.png",
    ),
    (
        "episode_placeholder_url",
        "Episode preview placeholder",
        "Used when an episode preview image is missing. Clear to use the default placeholder.",
        "600x400px",
        "/episode-placeholder.png",
    ),
    (
        "vod_series_poster_placeholder_url",
        "VOD/Series poster placeholder",
        "Used when VOD/Series poster or cover images are missing. Clear to use the default placeholder.",
        "600x900px",
        "/vod-series-poster-placeholder.png",
    ),
];

/// `config('proxy.…')` read from its environment variable: set, and not empty (`! empty()`).
fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| crate::xtream::features::php_env_truthy(value))
}

/// `PROXY_IMAGE_RESIZE_ENABLED`, when it's set (`!== null`), as a switch.
fn env_optimization() -> Option<bool> {
    std::env::var("PROXY_IMAGE_RESIZE_ENABLED")
        .ok()
        .filter(|value| !matches!(value.to_lowercase().as_str(), "null" | "(null)"))
        .map(|value| crate::xtream::features::php_env_truthy(&value))
}

/// A stored placeholder's URL (the `public` disk's path, under `/storage`).
fn placeholder_url(path: &str) -> String {
    if crate::support::php_url::is_valid(path) || path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/storage/{}", path.trim_start_matches('/'))
    }
}

/// A width field for one artwork size, locked when its environment variable is set.
fn profile_width(profile: ImageProfile, max: i64) -> Field {
    let field = Field::number(profile.setting_key(), profile.label(), Some(100), Some(max))
        .placeholder(&profile.default_width().to_string())
        .suffix("px max width")
        .help(profile.description())
        .visible_when("image_optimization_enabled");
    if env_value(profile.env_key()).is_some() {
        field.disabled(true).hint(ENV_HINT)
    } else {
        field
    }
}

/// `config('proxy.image_resize_max')`: the largest width a size may have.
fn max_width() -> i64 {
    std::env::var("PROXY_IMAGE_RESIZE_MAX")
        .ok()
        .map_or(1920, |value| crate::support::numbers::int(&value))
}

pub async fn show(user: Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    admin(&user)?;
    let settings = GeneralSettings::load().await?;

    let mut values = BTreeMap::new();
    for (name, default) in [
        ("logo_cache_permanent", json!(false)),
        ("logo_repository_enabled", json!(false)),
        ("image_optimization_enabled", json!(true)),
        ("image_quality", Value::Null),
    ] {
        values.insert(name.to_owned(), stored(&settings, name, default));
    }
    for profile in ImageProfile::ALL {
        let value = stored(&settings, profile.setting_key(), json!(profile.default_width()));
        values.insert(profile.setting_key().to_owned(), value);
    }
    for (name, ..) in PLACEHOLDERS {
        let url = settings
            .string(name)
            .filter(|path| !path.is_empty())
            .map(|path| placeholder_url(&path));
        values.insert(name.to_owned(), json!(url));
    }
    // What the environment sets shows in place of the stored value (`afterStateHydrated()`)
    let optimization_env = env_optimization();
    if let Some(enabled) = optimization_env {
        values.insert("image_optimization_enabled".into(), json!(enabled));
    }
    for profile in ImageProfile::ALL {
        if let Some(width) = env_value(profile.env_key()) {
            values.insert(profile.setting_key().to_owned(), json!(width));
        }
    }
    let quality_env = env_value("PROXY_IMAGE_RESIZE_QUALITY");
    if let Some(quality) = &quality_env {
        values.insert("image_quality".into(), json!(quality));
    }

    let mut optimize = Field::toggle("image_optimization_enabled", "Optimize cached artwork")
        .help("When off, artwork is served at its original size. Size changes apply to newly cached copies.")
        .column_span_full();
    if optimization_env.is_some() {
        optimize = optimize.disabled(true).hint(ENV_HINT);
    }
    let max = max_width();
    let mut optimization_fields = vec![optimize];
    optimization_fields.extend(ImageProfile::ALL.map(|profile| profile_width(profile, max)));
    let mut quality = Field::number("image_quality", "Image quality", Some(1), Some(100))
        .placeholder("70")
        .help("Encoder quality (1-100) for downscaled artwork. Leave empty for the default (70). Applies to newly cached copies; the source format is always kept.")
        .visible_when("image_optimization_enabled");
    if quality_env.is_some() {
        quality = quality.disabled(true).hint(ENV_HINT);
    }
    optimization_fields.push(quality);

    let placeholders = PLACEHOLDERS
        .iter()
        .map(|(name, label, info, size, default)| {
            Field::file(name, label, &IMAGE_TYPES)
                .image_preview(default)
                .info(info)
                .help(&format!("Recommended size: {size} for best results."))
        })
        .collect();

    let form = Form {
        url: "/settings/assets".into(),
        method: Method::Put,
        tabs: vec![FormTab::new(
            "assets",
            "Assets",
            vec![
                FormSection::new(
                    Some("Logo Cache"),
                    vec![
                        Field::toggle("logo_cache_permanent", "Keep cache permanently (disable expiry cleanup)")
                            .help("When enabled, expired cache cleanup will skip deletion. You can still refresh/clear cache manually."),
                        Field::toggle("logo_repository_enabled", "Enable Logo Repository endpoint")
                            .help("When enabled, /logo-repository endpoints are publicly accessible for apps like UHF."),
                        Field::buttons_row(
                            "logo_repository_actions",
                            vec![
                                FieldAction::link("view_repo", "View Logo Repository", "/logo-repository", true)
                                    .icon(Icon::ExternalLink),
                            ],
                        )
                        .visible_when("logo_repository_enabled"),
                    ],
                )
                .description("Manage logo cache behavior and storage used by logo proxy URLs."),
                FormSection::new(Some("Image Optimization"), optimization_fields)
                    .description("Cache artwork from the logo proxy, media servers and Schedules Direct as right-sized copies instead of full-resolution originals.")
                    .columns(2),
                FormSection::new(Some("Placeholder Images"), placeholders)
                    .description("Override app-wide placeholder images for logos, episode previews, and VOD/Series poster fallbacks.")
                    .columns(3),
            ],
        )],
        values,
        submit_label: "Save changes".into(),
    };

    let header_actions = vec![
        Action::visit("manage_assets", "Manage Assets", "/assets").icon(Icon::Image),
        Action::post(
            "clear_expired_logo_cache",
            "Clear Expired Logo Cache",
            "/settings/assets/clear-expired-logo-cache",
        )
        .icon(Icon::Trash2)
        .confirm(
            "Clear Expired Logo Cache",
            Some("Only expired logo cache entries (those older than 30 days). If permanent cache is enabled, nothing will be removed."),
            "Clear expired cache",
        ),
        Action::post("clear_logo_cache", "Clear All Logo Cache", "/settings/assets/clear-logo-cache")
            .icon(Icon::TriangleAlert)
            .variant(Variant::Destructive)
            .confirm(
                "Clear All Logo Cache",
                Some("Clearing the logo cache will remove all cached logo images. If permanent cache is enabled, it will be ignored. This action cannot be undone."),
                "I understand, clear now",
            ),
    ];

    Ok(SettingsPage {
        title: "Assets".into(),
        page: "assets".into(),
        form,
        header_actions,
        hidden_pages: hidden_pages(),
    }
    .render())
}

/// `maxValue(config('proxy.image_resize_max'))`: a width no larger than the cap.
pub struct MaxImageWidth;

impl ValidationRule for MaxImageWidth {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        let max = max_width();
        let width = field.value.and_then(|value| {
            value
                .as_number()
                .and_then(|number| number.as_f64())
                .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
        });
        match width {
            Some(width) if width > max as f64 => Err(field.reject(
                Message::new("The :attribute field must not be greater than :max.").with("max", max.to_string()),
            )),
            _ => Ok(()),
        }
    }
}

/// `AssetInventoryService::SAFE_IMAGE_MIME_TYPES`, for the file picker.
const IMAGE_TYPES: [&str; 7] = [
    "image/jpeg",
    "image/png",
    "image/gif",
    "image/webp",
    "image/bmp",
    "image/x-icon",
    "image/vnd.microsoft.icon",
];

/// The page's fields, each sent unless it's hidden; a placeholder only when one is picked.
#[laravel::input]
#[validate(anyone)]
pub struct AssetsForm {
    logo_cache_permanent: Sometimes<bool>,
    logo_repository_enabled: Sometimes<bool>,
    image_optimization_enabled: Sometimes<bool>,
    #[validate(min_value(100), MaxImageWidth, label = "Poster")]
    image_poster_width: Sometimes<Option<i64>>,
    #[validate(min_value(100), MaxImageWidth, label = "Backdrop")]
    image_backdrop_width: Sometimes<Option<i64>>,
    #[validate(min_value(100), MaxImageWidth, label = "Title logo")]
    image_title_logo_width: Sometimes<Option<i64>>,
    #[validate(min_value(100), MaxImageWidth, label = "Cast photo")]
    image_photo_width: Sometimes<Option<i64>>,
    #[validate(min_value(1), max_value(100), label = "Image quality")]
    image_quality: Sometimes<Option<i64>>,
    // `AssetInventoryService::SAFE_IMAGE_EXTENSIONS`
    #[validate(
        mimes("jpg", "jpeg", "png", "gif", "webp", "bmp", "ico"),
        extensions("jpg", "jpeg", "png", "gif", "webp", "bmp", "ico"),
        label = "Logo placeholder"
    )]
    logo_placeholder_url: Option<UploadedFile>,
    #[validate(
        mimes("jpg", "jpeg", "png", "gif", "webp", "bmp", "ico"),
        extensions("jpg", "jpeg", "png", "gif", "webp", "bmp", "ico"),
        label = "Episode preview placeholder"
    )]
    episode_placeholder_url: Option<UploadedFile>,
    #[validate(
        mimes("jpg", "jpeg", "png", "gif", "webp", "bmp", "ico"),
        extensions("jpg", "jpeg", "png", "gif", "webp", "bmp", "ico"),
        label = "VOD/Series poster placeholder"
    )]
    vod_series_poster_placeholder_url: Option<UploadedFile>,
    remove_logo_placeholder_url: Sometimes<bool>,
    remove_episode_placeholder_url: Sometimes<bool>,
    remove_vod_series_poster_placeholder_url: Sometimes<bool>,
}

pub async fn update(user: Authenticated<User>, Valid(input): Valid<AssetsForm>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let mut changes = Changes::default();
    changes.put("logo_cache_permanent", &input.logo_cache_permanent);
    changes.put("logo_repository_enabled", &input.logo_repository_enabled);
    // A value the environment sets isn't saved (`dehydrated()`)
    if env_optimization().is_none() {
        changes.put("image_optimization_enabled", &input.image_optimization_enabled);
    }
    for (profile, value) in [
        (ImageProfile::Poster, &input.image_poster_width),
        (ImageProfile::Backdrop, &input.image_backdrop_width),
        (ImageProfile::TitleLogo, &input.image_title_logo_width),
        (ImageProfile::Photo, &input.image_photo_width),
    ] {
        if env_value(profile.env_key()).is_some() {
            continue;
        }
        changes.put(profile.setting_key(), value);
    }
    if env_value("PROXY_IMAGE_RESIZE_QUALITY").is_none() {
        changes.put("image_quality", &input.image_quality);
    }
    for (name, file, remove) in [
        (
            "logo_placeholder_url",
            &input.logo_placeholder_url,
            &input.remove_logo_placeholder_url,
        ),
        (
            "episode_placeholder_url",
            &input.episode_placeholder_url,
            &input.remove_episode_placeholder_url,
        ),
        (
            "vod_series_poster_placeholder_url",
            &input.vod_series_poster_placeholder_url,
            &input.remove_vod_series_poster_placeholder_url,
        ),
    ] {
        if let Some(file) = file {
            let path = file.store(PLACEHOLDER_DIRECTORY).disk("public").await?;
            changes.set(name, json!(path));
        } else if matches!(remove, Sometimes::Present(true)) {
            changes.set(name, Value::Null);
        }
    }
    changes.save().await?;
    Ok(Redirect::back())
}

/// "Clear Expired Logo Cache" (`app:logo-cleanup --force`).
pub async fn clear_expired_logo_cache(user: Authenticated<User>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let settings = GeneralSettings::load().await?;
    laravel::task::spawn_blocking(move || logo_cache::clear_expired(&settings)).await?;
    toast(
        "success",
        "Expired logo cache cleared",
        Some("Expired logo cache files were removed successfully."),
    )?;
    Ok(Redirect::back())
}

/// "Clear All Logo Cache" (`app:logo-cleanup --force --all`).
pub async fn clear_logo_cache(user: Authenticated<User>) -> laravel::Result<Redirect> {
    admin(&user)?;
    laravel::task::spawn_blocking(logo_cache::clear_all).await?;
    toast(
        "success",
        "Logo cache cleared",
        Some(
            "The logo cache has been cleared. Logos will be fetched again on next request wherever logo proxy is enabled.",
        ),
    )?;
    Ok(Redirect::back())
}
