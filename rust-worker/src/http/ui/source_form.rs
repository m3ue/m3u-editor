//! A source's edit form (`EditPlaylist`, `PlaylistResource::getForm()`), tab by tab: General,
//! Auth and Scheduling so far. A tab not ported yet isn't drawn, so its fields aren't sent and its
//! columns keep their values.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::tz::TimeZone;
use laravel::validation::{Field as InputField, RuleError, Sometimes, ValidationRule, invalid};
use laravel_rust_wayfinder::Page;
use serde_json::json;

use super::default_auth::{self, UrlSafeCredential};
use super::resource::{Action, Choice, Field, Form, FormSection, FormTab, Icon, Method, toast};
use super::sources::{find, fresh_timestamp};
use crate::models::{MediaServerIntegration, Network, Playlist, PlaylistAuth, User};
use crate::playlist::actions;
use crate::support::cron::{self, NextRun};
use crate::support::settings::GeneralSettings;
use crate::support::{lang, php_date_format};

/// A source's form page.
#[derive(Page)]
#[page("sources/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

/// The edit page. A media server's source edits its integration instead, and a network's
/// playlist goes to the networks.
pub async fn edit(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Response> {
    let playlist = find(&user, id).await?;
    let integration = MediaServerIntegration::query()
        .filter(MediaServerIntegration::playlist_id.eq(playlist.id))
        .first()
        .await?;
    if let Some(integration) = integration {
        return Ok(Redirect::to(format!("/media-server-integrations/{}/edit", integration.id)).into_response());
    }
    // `NetworkResource::canAccess()`
    let networks = crate::xtream::features::proxy_integration_enabled() && user.has_permission("use_integrations");
    if networks
        && Network::query()
            .filter(Network::network_playlist_id.eq(playlist.id))
            .exists()
            .await?
    {
        return Ok(Redirect::to("/networks").into_response());
    }

    let settings = GeneralSettings::load().await?;
    Ok(Edit {
        title: playlist.name.clone(),
        actions: vec![Action::visit("view", "View Playlist", format!("/playlists/{}", playlist.id)).icon(Icon::Eye)],
        form: form(&playlist, &settings).await?,
    }
    .render()
    .into_response())
}

/// The form, filled with the source's values.
async fn form(playlist: &Playlist, settings: &GeneralSettings) -> laravel::Result<Form> {
    let timezone = settings.timezone();
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    // `DateFormatService::format()`: the columns hold the editor's wall clock, read as UTC
    let last_synced = playlist.synced.map_or_else(
        || lang::trans("Never", &[]),
        |at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format),
    );
    let next_sync = match cron::next_sync(&playlist.sync_interval, &timezone) {
        Some(at) => lang::trans(
            "Next scheduled sync: :date",
            &[("date", &php_date_format::format(&at, &date_format))],
        ),
        None => lang::trans(
            r#"Specify the CRON schedule for automatic sync, e.g. "0 3 * * *"."#,
            &[],
        ),
    };
    let cooldown = settings.failed_retry_cooldown_minutes().to_string();

    let general = FormTab::new(
        "general",
        "General",
        vec![FormSection::new(
            Some("General"),
            vec![
                Field::text("name", "Name")
                    .required()
                    .column_span_full()
                    .help("Enter the name of the playlist. Internal use only."),
                Field::toggle("short_urls_enabled", "Use Short URLs")
                    .column_span(2)
                    .help(
                        "When enabled, short URLs will be used for the playlist links. Save changes to generate the short URLs (or remove them).",
                    ),
                Field::toggle("edit_uuid", "View/Update Unique Identifier").column_span_full(),
                Field::text("uuid", "Unique Identifier")
                    .required()
                    .column_span_full()
                    .visible_when("edit_uuid")
                    .help("3-36 characters. Only letters, numbers, hyphens, and underscores are allowed.")
                    .hint(
                        "Be careful changing this value as this will change the URLs for the Playlist, its EPG, and HDHR.",
                    ),
            ],
        )
        .columns(3)],
    )
    .icon(Icon::Settings);

    let (auths, assigned) = auth_choices(playlist).await?;
    let auth = FormTab::new(
        "auth",
        "Auth",
        vec![
            FormSection::new(
                Some("Auth"),
                vec![
                    Field::multi_select("assigned_auth_ids", "Assigned Auths", auths)
                        .placeholder("Select auths or leave empty")
                        .help("Simple authentication for playlist access.")
                        .hint("Only unassigned auths are available. Each auth can only be assigned to one playlist at a time. You will also be able to access the Xtream API using any assigned auths."),
                ],
            ),
            default_auth::section(),
        ],
    )
    .icon(Icon::KeyRound);

    let scheduling = FormTab::new(
        "scheduling",
        "Scheduling",
        vec![FormSection::new(
            Some("Scheduling"),
            vec![
                Field::toggle("auto_sync", "Automatically sync playlist")
                    .on()
                    .help("When enabled, the playlist will be automatically re-synced at the specified interval."),
                Field::toggle("backup_before_sync", "Backup Before Sync")
                    .help("When enabled, a backup will be created before syncing."),
                Field::cron("sync_interval", "Sync Schedule")
                    .column_span_full()
                    .visible_when("auto_sync")
                    .suffix(settings.timezone_name())
                    .placeholder("0 0 * * *")
                    .help(&next_sync),
                Field::toggle("auto_resync_on_failure", "Auto resync on failure")
                    .on()
                    .visible_when("auto_sync")
                    .help("When enabled, a failed sync is retried automatically before waiting for the next scheduled sync. Invalidated syncs always wait for the next scheduled sync."),
                Field::number("auto_resync_retries", "Max retry attempts", Some(1), Some(10))
                    .default("3")
                    .visible_when("auto_sync")
                    .visible_when("auto_resync_on_failure")
                    .help(&lang::trans(
                        "Number of retry attempts before waiting for the next scheduled sync. Each retry waits :minutes minutes (Settings > Sync Options).",
                        &[("minutes", &cooldown)],
                    )),
                Field::display("last_synced", "Last Synced", last_synced).column_span_full(),
            ],
        )
        .columns(2)],
    )
    .icon(Icon::CalendarClock);

    let values = BTreeMap::from([
        ("name".to_owned(), json!(playlist.name)),
        ("short_urls_enabled".to_owned(), json!(playlist.short_urls_enabled)),
        ("edit_uuid".to_owned(), json!(false)),
        ("uuid".to_owned(), json!(playlist.uuid)),
        ("auto_sync".to_owned(), json!(playlist.auto_sync)),
        ("backup_before_sync".to_owned(), json!(playlist.backup_before_sync)),
        ("sync_interval".to_owned(), json!(playlist.sync_interval)),
        (
            "auto_resync_on_failure".to_owned(),
            json!(playlist.auto_resync_on_failure),
        ),
        ("auto_resync_retries".to_owned(), json!(playlist.auto_resync_retries)),
        ("assigned_auth_ids".to_owned(), json!(assigned)),
        ("default_auth_mode".to_owned(), json!(playlist.default_auth_mode)),
        (
            "default_auth_password".to_owned(),
            json!(playlist.default_auth_password),
        ),
    ]);

    Ok(Form {
        url: format!("/playlists/{}", playlist.id),
        method: Method::Put,
        tabs: vec![general, auth, scheduling],
        values,
        submit_label: "Save changes".to_owned(),
    })
}

/// The Playlist Auths the source may have: those assigned to it ("(currently assigned)"),
/// then the owner's that no playlist has. Also the assigned ones' ids.
async fn auth_choices(playlist: &Playlist) -> laravel::Result<(Vec<Choice>, Vec<String>)> {
    let assigned_ids = assigned_auth_ids(playlist.id).await?;
    let taken: Vec<i64> = db::table("authenticatables").pluck("playlist_auth_id").await?;
    let assigned = PlaylistAuth::query()
        .filter(PlaylistAuth::id.is_in(assigned_ids.clone()))
        .order_by(PlaylistAuth::id.asc())
        .get()
        .await?;
    let unassigned = PlaylistAuth::query()
        .filter(PlaylistAuth::user_id.eq(playlist.user_id) & PlaylistAuth::id.is_not_in(taken))
        .order_by(PlaylistAuth::id.asc())
        .get()
        .await?;
    let name = |auth: &PlaylistAuth| auth.name.clone().unwrap_or_default();
    let choices = assigned
        .iter()
        .map(|auth| Choice::new(&auth.id.to_string(), &format!("{} (currently assigned)", name(auth))))
        .chain(
            unassigned
                .iter()
                .map(|auth| Choice::new(&auth.id.to_string(), &name(auth))),
        )
        .collect();
    Ok((choices, assigned_ids.iter().map(i64::to_string).collect()))
}

/// The Playlist Auths assigned to the source (`playlistAuths()`).
async fn assigned_auth_ids(playlist_id: i64) -> laravel::Result<Vec<i64>> {
    db::table("authenticatables")
        .filter(col("authenticatable_type").eq("playlist") & col("authenticatable_id").eq(playlist_id))
        .order_by(col("playlist_auth_id").asc())
        .pluck("playlist_auth_id")
        .await
}

/// The `Cron` rule: a cron expression with a date that matches it.
struct Cron;

impl ValidationRule for Cron {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        let Some(expression) = field.value.and_then(|value| value.as_str()) else {
            return Ok(());
        };
        match cron::next_run(expression, &TimeZone::UTC) {
            NextRun::At(_) => Ok(()),
            NextRun::Invalid => Err(field.reject("The :attribute must be a valid CRON expression.")),
            NextRun::Never => {
                Err(field.reject("The :attribute is syntactically valid but never occurs on a calendar."))
            }
        }
    }
}

/// `Rule::unique('playlist_aliases', 'uuid')`: no alias has the UUID.
struct NotAnAlias;

impl ValidationRule for NotAnAlias {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        let Some(uuid) = field.value.and_then(|value| value.as_str()) else {
            return Ok(());
        };
        let taken = db::table("playlist_aliases")
            .filter(col("uuid").eq(uuid))
            .exists()
            .await?;
        if taken {
            return Err(field.reject("The :attribute has already been taken."));
        }
        Ok(())
    }
}

/// The form's fields, each sent only while its tab draws it and it isn't hidden.
#[laravel::input]
#[validate(anyone)]
pub struct SourceForm {
    #[validate(required)]
    name: Sometimes<String>,
    short_urls_enabled: Sometimes<bool>,
    #[validate(
        required,
        min_length(3),
        max_length(36),
        regex(r"\A[a-zA-Z0-9_\-]+\z"),
        unique(Playlist::uuid, ignore = route("record")),
        NotAnAlias,
        label = "Unique Identifier"
    )]
    uuid: Sometimes<String>,
    auto_sync: Sometimes<bool>,
    backup_before_sync: Sometimes<bool>,
    #[validate(Cron, label = "Sync Schedule")]
    sync_interval: Sometimes<Option<String>>,
    auto_resync_on_failure: Sometimes<bool>,
    #[validate(min_value(1), max_value(10), label = "Max retry attempts")]
    auto_resync_retries: Sometimes<i16>,
    assigned_auth_ids: Sometimes<Vec<String>>,
    #[validate(one_of("disabled", "uuid", "custom"), label = "Default login")]
    default_auth_mode: Sometimes<String>,
    #[validate(required, UrlSafeCredential, label = "Custom Password")]
    default_auth_password: Sometimes<String>,
}

/// Save the form (`$playlist->update($data)`).
pub async fn update(user: Authenticated<User>, Params(id): Params<i64>, request: Request) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    let input: SourceForm = request.validate().await?;

    let mut after = playlist.clone();
    if let Sometimes::Present(name) = input.name {
        after.name = name;
    }
    if let Sometimes::Present(enabled) = input.short_urls_enabled {
        after.short_urls_enabled = enabled;
    }
    if let Sometimes::Present(uuid) = input.uuid {
        after.uuid = uuid;
    }
    if let Sometimes::Present(auto_sync) = input.auto_sync {
        after.auto_sync = auto_sync;
    }
    if let Sometimes::Present(backup) = input.backup_before_sync {
        after.backup_before_sync = backup;
    }
    if let Sometimes::Present(interval) = input.sync_interval {
        after.sync_interval = interval.unwrap_or_default();
    }
    if let Sometimes::Present(resync) = input.auto_resync_on_failure {
        after.auto_resync_on_failure = resync;
    }
    if let Sometimes::Present(retries) = input.auto_resync_retries {
        after.auto_resync_retries = retries;
    }
    if let Sometimes::Present(mode) = input.default_auth_mode {
        after.default_auth_mode = mode;
    }
    if let Sometimes::Present(password) = input.default_auth_password {
        if default_auth::password_taken(user.id, &password, ("playlists", playlist.id)).await? {
            invalid!(default_auth_password => lang::trans("Another of your playlists already uses this password.", &[]));
        }
        after.default_auth_password = Some(password);
    }
    let now = fresh_timestamp().await?;
    // "Assigned Auths" (saved directly, not a column): only those the field offered
    if let Sometimes::Present(picked) = input.assigned_auth_ids {
        let (offered, _) = auth_choices(&playlist).await?;
        let picked: Vec<i64> = picked
            .iter()
            .filter(|id| offered.iter().any(|choice| &choice.value == *id))
            .filter_map(|id| id.parse().ok())
            .collect();
        actions::assign_auths(playlist.id, &assigned_auth_ids(playlist.id).await?, &picked, now).await?;
    }

    let root = crate::http::base_url::root_url(&request);
    actions::save(&playlist, &after, Some(&root), now).await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}
