//! Settings > Sync Options (`ManageSyncSettings`): provider rate limiting and concurrency,
//! sync invalidation and retries, and the default stream file settings.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::{Value, json};

use super::{Changes, ENV_HINT, SettingsPage, admin, hidden_pages, stored};
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{Field, Form, FormSection, FormTab, Method, toast};
use crate::models::{StreamFileSetting, User};
use crate::support::settings::GeneralSettings;

/// `! empty(config('dev.…'))`: an environment value that's set and not falsy.
fn env_set(value: Option<String>) -> Option<String> {
    value.filter(|value| crate::xtream::features::php_env_truthy(value))
}

/// What the environment sets over the page's fields.
struct Overrides {
    invalidate_import: Option<String>,
    cooldown: Option<String>,
    channels: Option<String>,
    series: Option<String>,
    groups: Option<String>,
}

impl Overrides {
    fn load() -> Self {
        let editor = crate::config::editor();
        Self {
            invalidate_import: env_set(editor.invalidate_import),
            cooldown: env_set(editor.failed_retry_cooldown_minutes),
            channels: env_set(editor.invalidate_import_threshold),
            series: env_set(editor.invalidate_import_series_threshold),
            groups: env_set(editor.invalidate_import_group_threshold),
        }
    }
}

/// A removal threshold's field, locked when the environment sets it.
fn threshold(name: &str, label: &str, env: Option<&String>, default: &str, info: &str, help: &str) -> Field {
    let field = Field::number(name, label, None, None)
        .placeholder(env.map_or(default, String::as_str))
        .info(info)
        .help(help)
        .visible_when("invalidate_import");
    match env {
        Some(_) => field.disabled(true).hint(ENV_HINT),
        None => field,
    }
}

pub async fn show(user: Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    admin(&user)?;
    let settings = GeneralSettings::load().await?;
    let overrides = Overrides::load();

    let mut values = BTreeMap::new();
    for (name, default) in [
        ("enable_provider_request_delay", json!(false)),
        ("provider_max_concurrent_requests", json!(2)),
        ("provider_request_delay_ms", json!(500)),
        ("invalidate_import", json!(false)),
        ("failed_retry_cooldown_minutes", json!(15)),
        ("invalidate_import_threshold", json!(100)),
        ("invalidate_import_series_threshold", json!(100)),
        ("invalidate_import_group_threshold", json!(50)),
    ] {
        values.insert(name.to_owned(), stored(&settings, name, default));
    }
    for name in [
        "default_series_stream_file_setting_id",
        "default_vod_stream_file_setting_id",
    ] {
        let id = settings.value(name).map(crate::support::json::to_string);
        values.insert(name.to_owned(), json!(id));
    }
    if let Some(value) = &overrides.invalidate_import {
        values.insert(
            "invalidate_import".into(),
            json!(crate::xtream::features::php_env_truthy(value)),
        );
    }
    for (name, env) in [
        ("failed_retry_cooldown_minutes", &overrides.cooldown),
        ("invalidate_import_threshold", &overrides.channels),
        ("invalidate_import_series_threshold", &overrides.series),
        ("invalidate_import_group_threshold", &overrides.groups),
    ] {
        if let Some(value) = env {
            values.insert(name.to_owned(), json!(value));
        }
    }

    let mut invalidate = Field::toggle("invalidate_import", "Enable sync invalidation")
        .help("Cancel a sync that would remove more content than the configured thresholds allow.");
    if overrides.invalidate_import.is_some() {
        invalidate = invalidate.disabled(true).hint(ENV_HINT);
    }
    let mut cooldown = Field::number("failed_retry_cooldown_minutes", "Failed sync retry cooldown", Some(1), None)
        .placeholder("15")
        .suffix("minutes")
        .info("Sources only retry when \"Auto resync on failure\" is enabled on the source, up to its max retry attempts. Invalidated source syncs always wait for the next scheduled sync.")
        .help("Minutes to wait before automatically retrying a failed playlist or EPG sync.");
    if overrides.cooldown.is_some() {
        cooldown = cooldown.disabled(true).hint(ENV_HINT);
    }
    let mut invalidation_fields = vec![invalidate, cooldown];
    // The thresholds hide while the environment sets the switch
    if overrides.invalidate_import.is_none() {
        invalidation_fields.extend([
            threshold(
                "invalidate_import_threshold",
                "Channel removal threshold",
                overrides.channels.as_ref(),
                "100",
                "Some providers frequently remove and re-add groups/categories, which can lead to channels be removed during sync. This setting helps prevent large-scale removals by canceling the sync if the defined number of channels would be removed.",
                "If sync will remove more than this number of channels, the sync will be canceled.",
            ),
            threshold(
                "invalidate_import_series_threshold",
                "Series removal threshold",
                overrides.series.as_ref(),
                "100",
                "Cancel the sync if this many series would be removed. Helps protect against provider API responses that omit series data temporarily.",
                "If sync will remove more than this number of series, the sync will be canceled.",
            ),
            threshold(
                "invalidate_import_group_threshold",
                "Group/category removal threshold",
                overrides.groups.as_ref(),
                "50",
                "Cancel the sync if this many groups or categories would be removed. Useful for catching provider outages that drop entire category lists.",
                "If sync will remove more than this number of groups/categories, the sync will be canceled.",
            ),
        ]);
    }

    let form = Form {
        url: "/settings/sync".into(),
        method: Method::Put,
        tabs: vec![FormTab::new(
            "sync",
            "Sync Options",
            vec![
                FormSection::new(
                    Some("Provider Rate Limiting & Concurrency"),
                    vec![
                        Field::toggle("enable_provider_request_delay", "Enable request delay")
                            .help("When enabled, a delay will be added between requests to the provider during playlist and EPG syncs and other stream processing tasks.")
                            .column_span(2),
                        Field::number("provider_max_concurrent_requests", "Max concurrent requests", Some(1), None)
                            .info("Set to 1 to process one request at a time per provider account. Other accounts can run in parallel.")
                            .help("Maximum simultaneous requests per provider account. Playlists using the same provider address and credentials share this limit. Public feeds share a limit per provider address. This setting also controls batch probing and channel scrubbing.")
                            .column_span(2),
                        Field::number("provider_request_delay_ms", "Request delay", Some(100), Some(10000))
                            .step(100.0)
                            .suffix("ms")
                            .info("Recommended: 500-2000ms. Higher values reduce load on provider but increase sync time.")
                            .help("Minimum delay between provider requests, in milliseconds.")
                            .visible_when("enable_provider_request_delay"),
                    ],
                )
                .description("Control request concurrency for parallel processing and add delays between requests to avoid provider rate limiting.")
                .columns(4),
                FormSection::new(Some("Sync Invalidation & Retries"), invalidation_fields)
                    .description("Cancel syncs that would remove too much content, and control how long failed syncs wait before they are retried.")
                    .columns(2),
                FormSection::new(
                    Some("Series stream file settings"),
                    vec![
                        Field::select(
                            "default_series_stream_file_setting_id",
                            "Default Series Stream File Setting",
                            StreamFileSetting::choices(user.id, "series").await?,
                        )
                        .info("Stream File Settings can be created and managed in Playlist > Stream File Settings. Settings can be overridden at the Category level or per-Series.")
                        .link("Manage Stream File Settings", "/stream-file-settings")
                        .help("Leave empty to disable .strm file generation for series. Priority: Series > Category > Global."),
                    ],
                )
                .description("Select a Stream File Setting for series .strm file generation."),
                FormSection::new(
                    Some("VOD stream file settings"),
                    vec![
                        Field::select(
                            "default_vod_stream_file_setting_id",
                            "Default VOD Stream File Setting",
                            StreamFileSetting::choices(user.id, "vod").await?,
                        )
                        .info("Stream File Settings can be created and managed in Playlist > Stream File Settings. Settings can be overridden at the Group level or per-VOD channel.")
                        .link("Manage Stream File Settings", "/stream-file-settings")
                        .help("Leave empty to disable .strm file generation for VOD. Priority: VOD > Group > Global."),
                    ],
                )
                .description("Select a Stream File Setting for VOD .strm file generation. "),
            ],
        )],
        values,
        submit_label: "Save changes".into(),
    }
    .rules_from::<SyncForm>();

    Ok(SettingsPage {
        title: "Sync Options".into(),
        page: "sync".into(),
        form,
        header_actions: vec![crate::http::handlers::ui::tools::queue_monitor::reset_queue_action(
            "/settings/sync/reset-queue".into(),
        )],
        hidden_pages: hidden_pages(),
    }
    .render())
}

/// The page's fields, each sent unless it's hidden.
#[laravel::input]
#[validate(anyone)]
pub struct SyncForm {
    enable_provider_request_delay: Sometimes<bool>,
    #[validate(required, min_value(1), label = "Max concurrent requests")]
    provider_max_concurrent_requests: Sometimes<i64>,
    #[validate(required, min_value(100), max_value(10000), label = "Request delay")]
    provider_request_delay_ms: Sometimes<i64>,
    invalidate_import: Sometimes<bool>,
    #[validate(min_value(1), label = "Failed sync retry cooldown")]
    failed_retry_cooldown_minutes: Sometimes<Option<i64>>,
    invalidate_import_threshold: Sometimes<Option<f64>>,
    invalidate_import_series_threshold: Sometimes<Option<f64>>,
    invalidate_import_group_threshold: Sometimes<Option<f64>>,
    default_series_stream_file_setting_id: Sometimes<Option<String>>,
    default_vod_stream_file_setting_id: Sometimes<Option<String>>,
}

/// A stream file setting id the user picked, when it's one of theirs of that kind.
async fn setting_id(user: &User, value: &Sometimes<Option<String>>, kind: &str) -> laravel::Result<Option<Value>> {
    let Sometimes::Present(value) = value else {
        return Ok(None);
    };
    let Some(id) = value.as_deref().and_then(|id| id.parse::<i64>().ok()) else {
        return Ok(Some(Value::Null));
    };
    let mine = StreamFileSetting::owned_by(id, user.id, kind).await?;
    Ok(Some(if mine { json!(id) } else { Value::Null }))
}

/// A whole number as a whole number (`numeric()` accepts `100.0`).
fn whole(value: &Sometimes<Option<f64>>) -> Sometimes<Option<Value>> {
    match value {
        Sometimes::Present(number) => Sometimes::Present(number.map(|number| {
            if number.fract() == 0.0 {
                json!(number as i64)
            } else {
                json!(number)
            }
        })),
        Sometimes::Missing => Sometimes::Missing,
    }
}

pub async fn update(user: Authenticated<User>, Valid(input): Valid<SyncForm>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let overrides = Overrides::load();
    let mut changes = Changes::default();
    changes.put("enable_provider_request_delay", &input.enable_provider_request_delay);
    changes.put(
        "provider_max_concurrent_requests",
        &input.provider_max_concurrent_requests,
    );
    changes.put("provider_request_delay_ms", &input.provider_request_delay_ms);
    // A value the environment sets isn't saved (`dehydrated()`)
    if overrides.invalidate_import.is_none() {
        changes.put("invalidate_import", &input.invalidate_import);
    }
    if overrides.cooldown.is_none() {
        changes.put("failed_retry_cooldown_minutes", &input.failed_retry_cooldown_minutes);
    }
    for (name, value, env) in [
        (
            "invalidate_import_threshold",
            &input.invalidate_import_threshold,
            &overrides.channels,
        ),
        (
            "invalidate_import_series_threshold",
            &input.invalidate_import_series_threshold,
            &overrides.series,
        ),
        (
            "invalidate_import_group_threshold",
            &input.invalidate_import_group_threshold,
            &overrides.groups,
        ),
    ] {
        if env.is_none() {
            changes.put(name, &whole(value));
        }
    }
    for (name, value, kind) in [
        (
            "default_series_stream_file_setting_id",
            &input.default_series_stream_file_setting_id,
            "series",
        ),
        (
            "default_vod_stream_file_setting_id",
            &input.default_vod_stream_file_setting_id,
            "vod",
        ),
    ] {
        if let Some(id) = setting_id(&user, value, kind).await? {
            changes.set(name, id);
        }
    }
    changes.save().await?;
    Ok(Redirect::back())
}

/// Reset Queue, with the Sync Options' longer toast.
pub async fn reset_queue(user: Authenticated<User>) -> laravel::Result<Redirect> {
    admin(&user)?;
    crate::support::restart_queue::reset(fresh_timestamp().await?).await?;
    toast(
        "success",
        "Queue reset",
        Some(
            "The queue workers have been restarted and any pending jobs flushed. You may need to manually sync any Playlists or EPGs that were in progress.",
        ),
    )?;
    Ok(Redirect::back())
}
