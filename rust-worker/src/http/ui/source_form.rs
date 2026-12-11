//! A source's edit form (`EditPlaylist`, `PlaylistResource::getForm()`), tab by tab: General,
//! Auth, Type (without its Provider Profiles yet) and Scheduling so far. A tab not ported yet isn't drawn, so its fields aren't sent and its
//! columns keep their values.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::http::UploadedFile;
use laravel::prelude::*;
use laravel::time::tz::TimeZone;
use laravel::validation::{Field as InputField, RuleError, Sometimes, ValidationRule, invalid};
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use super::default_auth::{self, UrlSafeCredential};
use super::resource::{
    Action, Choice, Field, FieldAction, Form, FormSection, FormTab, Icon, Method, persistent_toast, toast,
};
use super::sources::{find, fresh_timestamp};
use super::url_rules::{UrlIsAllowed, UrlOrLocalPath};
use crate::media::vod_metadata::Xtream;
use crate::models::{MediaServerIntegration, Network, Playlist, PlaylistAuth, User};
use crate::playlist::{actions, xtream_account, xtream_connection};
use crate::support::cron::{self, NextRun};
use crate::support::settings::GeneralSettings;
use crate::support::{json as php_json, lang, php_date_format};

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

    let types = type_tab(playlist);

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

    let config = |key: &str| playlist.config(key).cloned().unwrap_or(Value::Null);
    let fallback_urls: Vec<String> = crate::playlist::output::items(playlist.xtream_fallback_urls.as_ref())
        .iter()
        .map(php_json::to_string)
        .collect();
    let values = BTreeMap::from([
        ("xtream".to_owned(), json!(if playlist.xtream { "1" } else { "0" })),
        ("xtream_url".to_owned(), config("url")),
        ("xtream_fallback_urls".to_owned(), json!(fallback_urls)),
        ("xtream_username".to_owned(), config("username")),
        ("xtream_password".to_owned(), config("password")),
        ("xtream_output".to_owned(), config("output")),
        ("xtream_import_options".to_owned(), config("import_options")),
        (
            "xtream_import_epg".to_owned(),
            json!(php_json::truthy(&config("import_epg"))),
        ),
        ("url".to_owned(), json!(playlist.url)),
        ("user_agent".to_owned(), json!(playlist.user_agent)),
        (
            "disable_ssl_verification".to_owned(),
            json!(playlist.disable_ssl_verification),
        ),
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
        tabs: vec![general, auth, types, scheduling],
        values,
        submit_label: "Save changes".to_owned(),
    })
}

/// The Type tab: an M3U URL or file, or an Xtream account (its URL and failover URLs, its
/// credentials and what it imports), then the request settings.
fn type_tab(playlist: &Playlist) -> FormTab {
    let xtream_only = |field: Field| field.visible_when_equals("xtream", "1");
    let m3u_only = |field: Field| field.visible_when_equals("xtream", "0");

    let mut source = vec![
        Field::buttons(
            "xtream",
            "Playlist type",
            vec![
                Choice::new("0", "m3u8 url or local file").icon(Icon::Link),
                Choice::new("1", "Xtream API").icon(Icon::Zap),
            ],
        )
        .default("0")
        .column_span_full(),
        xtream_only(
            Field::text("xtream_url", "Xtream API URL")
                .required()
                .column_span_full()
                .help("Enter the full url, using <url>:<port> format - without trailing slash (/).")
                .action(
                    FieldAction::new(
                        "test_xtream_connection",
                        "Test connection",
                        format!("/playlists/{}/test-xtream", playlist.id),
                    )
                    .icon(Icon::Signal)
                    .tooltip("Test Xtream API connection using the credentials below")
                    .sends(&[
                        "xtream_url",
                        "xtream_username",
                        "xtream_password",
                        "user_agent",
                        "disable_ssl_verification",
                    ]),
                ),
        ),
        m3u_only(
            Field::text("url", "URL or Local file path")
                .column_span_full()
                .help("Enter the URL of the playlist file. If this is a local file, you can enter a full or relative path. If changing URL, the playlist will be re-imported. Use with caution as this could lead to data loss if the new playlist differs from the old one."),
        ),
        m3u_only(
            Field::file("uploads", "File", &[])
                .column_span_full()
                .help("Upload the playlist file. This will be used to import groups and channels."),
        ),
    ];
    // Filament's upload field shows the stored file; this one can't, so it's named beside it
    if let Some(upload) = playlist.upload_path() {
        let name = upload.rsplit('/').next().unwrap_or(&upload).to_owned();
        source.push(m3u_only(
            Field::display("current_upload", "Current file", name).column_span_full(),
        ));
    }

    FormTab::new(
        "type",
        "Type",
        vec![
            FormSection::new(Some("Type"), source).columns(2),
            FormSection::new(
                Some("DNS failover URLs"),
                vec![
                    Field::list("xtream_fallback_urls", "Alternative URLs", "Add URL", Some(10))
                        .column_span_full()
                        .help("Alternative Xtream API URLs. If the primary URL fails during a sync, these will be tried in order (same credentials are used for all URLs).")
                        .hint("Alternative Xtream API URLs to try if the primary URL fails during a sync operation. Stream URLs will be automatically updated to the resolved URL.")
                        .item_action(
                            FieldAction::new(
                                "test_dns_url",
                                "Test",
                                format!("/playlists/{}/test-fallback-url", playlist.id),
                            )
                            .icon(Icon::Signal)
                            .tooltip("Test connection to this fallback URL")
                            .sends(&["user_agent", "disable_ssl_verification"]),
                        ),
                ],
            )
            .visible_when_equals("xtream", "1"),
            FormSection::new(
                Some("Config"),
                vec![
                    Field::text("xtream_username", "Xtream API Username").required(),
                    Field::password("xtream_password", "Xtream API Password").required(),
                    Field::select(
                        "xtream_output",
                        "Input Stream Format",
                        [
                            ("ts".to_owned(), "MPEG-TS (.ts)".to_owned()),
                            ("m3u8".to_owned(), "HLS (.m3u8)".to_owned()),
                        ],
                    )
                    .required()
                    .default("ts")
                    .hint("This is the format that will be used for the imported streams. If you change this later, the playlist will need to be synced for the changes to be applied."),
                    Field::checkboxes(
                        "xtream_import_options",
                        "Groups and Streams to Import",
                        [("live", "Live"), ("vod", "VOD"), ("series", "Series")]
                            .map(|(value, label)| (value.to_owned(), label.to_owned(), None)),
                    )
                    .column_span(2)
                    .help("NOTE: Playlist series can be managed in the Series section. You will need to enabled the VOD channels and Series you wish to import metadata for as it will only be imported for enabled channels and series."),
                    Field::toggle("xtream_import_epg", "Import EPG")
                        .on()
                        .help("If your provider supports EPG, you can import it automatically."),
                ],
            )
            .columns(3)
            .visible_when_equals("xtream", "1"),
            FormSection::new(
                None,
                vec![
                    Field::text("user_agent", "User Agent")
                        .required()
                        .column_span(2)
                        .help("User agent string to use for fetching the playlist."),
                    Field::toggle("disable_ssl_verification", "Disable SSL verification")
                        .help("Only disable this if you are having issues."),
                ],
            )
            .columns(3),
        ],
    )
    .icon(Icon::FileText)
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
    #[validate(one_of("0", "1"), label = "Playlist type")]
    xtream: Sometimes<String>,
    #[validate(required, max_length(4000), url, UrlIsAllowed, label = "Xtream API URL")]
    xtream_url: Sometimes<String>,
    #[validate(
        max_items(10),
        each(required, max_length(4000), url, UrlIsAllowed),
        label = "Alternative URLs"
    )]
    xtream_fallback_urls: Sometimes<Vec<String>>,
    #[validate(required, label = "Xtream API Username")]
    xtream_username: Sometimes<String>,
    #[validate(required, label = "Xtream API Password")]
    xtream_password: Sometimes<String>,
    #[validate(required, one_of("ts", "m3u8"), label = "Input Stream Format")]
    xtream_output: Sometimes<String>,
    #[validate(each(one_of("live", "vod", "series")), label = "Groups and Streams to Import")]
    xtream_import_options: Sometimes<Vec<String>>,
    xtream_import_epg: Sometimes<bool>,
    #[validate(max_length(255), UrlOrLocalPath, UrlIsAllowed, label = "URL or Local file path")]
    url: Sometimes<Option<String>>,
    #[validate(file, label = "File")]
    uploads: Option<UploadedFile>,
    #[validate(required, label = "User Agent")]
    user_agent: Sometimes<String>,
    disable_ssl_verification: Sometimes<bool>,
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
    if let Sometimes::Present(xtream) = &input.xtream {
        after.xtream = xtream == "1";
    }
    // The `xtream_config.*` fields fill the config's keys, keeping the rest
    let mut config = after
        .xtream_config
        .clone()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let mut config_changed = false;
    for (key, value) in [
        ("url", input.xtream_url.present().map(|url| json!(url))),
        (
            "username",
            input.xtream_username.present().map(|username| json!(username)),
        ),
        (
            "password",
            input.xtream_password.present().map(|password| json!(password)),
        ),
        ("output", input.xtream_output.present().map(|output| json!(output))),
        (
            "import_options",
            input.xtream_import_options.present().map(|options| json!(options)),
        ),
        ("import_epg", input.xtream_import_epg.present().map(|epg| json!(epg))),
    ] {
        if let Some(value) = value {
            config[key] = value;
            config_changed = true;
        }
    }
    if config_changed {
        after.xtream_config = Some(config);
    }
    if let Sometimes::Present(urls) = input.xtream_fallback_urls {
        after.xtream_fallback_urls = Some(json!(urls));
    }
    if let Sometimes::Present(url) = input.url {
        after.url = url.filter(|url| !url.is_empty());
    }
    // `requiredWithout('uploads')` (and the file's `requiredWithout('url')`): an M3U source
    // needs one, and a file already uploaded counts
    if input.xtream.present().is_some()
        && !after.xtream
        && after.url.is_none()
        && input.uploads.is_none()
        && playlist.upload_path().is_none()
    {
        invalid!(url => lang::trans(
            "The :attribute field is required when :values is not present.",
            &[
                ("attribute", &lang::trans("URL or Local file path", &[])),
                ("values", &lang::trans("File", &[])),
            ],
        ));
    }
    if let Some(file) = input.uploads {
        // `FileUpload::make('uploads')->disk('local')->directory('playlist')`, its path cast to JSON
        let path = file.store("playlist").disk("local").await?;
        after.uploads = Some(json!(path).to_string());
    }
    if let Sometimes::Present(agent) = input.user_agent {
        after.user_agent = Some(agent);
    }
    if let Sometimes::Present(disabled) = input.disable_ssl_verification {
        after.disable_ssl_verification = disabled;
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

/// What a connection test sends: the form's credentials and request settings, and a failover
/// URL's `value`.
#[laravel::input]
#[validate(anyone)]
pub struct ConnectionTest {
    xtream_url: Option<String>,
    xtream_username: Option<String>,
    xtream_password: Option<String>,
    user_agent: Option<String>,
    disable_ssl_verification: Option<bool>,
    value: Option<String>,
}

/// "Test connection" beside the Xtream API URL: the form's (unsaved) account.
pub async fn test_xtream(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ConnectionTest>,
) -> laravel::Result<Redirect> {
    find(&user, id).await?;
    let filled = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
    let (Some(url), Some(username), Some(password)) = (
        filled(&input.xtream_url),
        filled(&input.xtream_username),
        filled(&input.xtream_password),
    ) else {
        toast(
            "warning",
            "Missing Credentials",
            Some("Please fill in the Xtream API URL, username, and password before testing."),
        )?;
        return Ok(Redirect::back());
    };
    test_connection(
        url,
        username,
        password,
        &input,
        "No valid response from the Xtream API. Check your URL, username, and password.",
    )
    .await?;
    Ok(Redirect::back())
}

/// A failover URL's "Test": the URL with the source's saved credentials.
pub async fn test_fallback_url(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ConnectionTest>,
) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    let Some(url) = input.value.clone().filter(|url| !url.is_empty()) else {
        toast("warning", "Missing URL", Some("Please enter a URL first."))?;
        return Ok(Redirect::back());
    };
    let saved = |key: &str| {
        playlist
            .config(key)
            .filter(|value| php_json::truthy(value))
            .map(php_json::to_string)
    };
    let (Some(username), Some(password)) = (saved("username"), saved("password")) else {
        toast(
            "warning",
            "Missing Credentials",
            Some("Save the playlist with Xtream credentials before testing a fallback URL."),
        )?;
        return Ok(Redirect::back());
    };
    test_connection(
        url,
        username,
        password,
        &input,
        "No valid response from the Xtream API. Check the URL and credentials.",
    )
    .await?;
    Ok(Redirect::back())
}

/// `XtreamService::make(xtream_config: ..)->withRequestSettings(..)->userInfo(timeout: 10)`,
/// told in a toast: the account's details (kept until closed), or why it failed.
async fn test_connection(
    url: String,
    username: String,
    password: String,
    input: &ConnectionTest,
    no_response: &str,
) -> laravel::Result<()> {
    let xtream = Xtream {
        server: url.clone(),
        username,
        password,
        fallback_urls: Vec::new(),
        user_agent: input
            .user_agent
            .clone()
            .filter(|agent| !agent.is_empty())
            .unwrap_or_else(|| xtream_connection::DEFAULT_USER_AGENT.to_owned()),
        verify_tls: !input.disable_ssl_verification.unwrap_or(false),
        retry_limit: 5,
    };
    let limited = xtream_connection::is_rate_limited(&xtream).await;
    let outcome = xtream_account::user_info(xtream.clone(), 10, limited).await;
    if outcome.cooldown_started {
        xtream_connection::start_rate_limit_cooldown(&xtream).await;
    }
    let info = outcome.info.unwrap_or(Value::Null);
    let user_info = info.get("user_info").filter(|user_info| !user_info.is_null());
    let Some(user_info) = user_info else {
        // A call that threw (rate limited, every URL down) says why, as the `catch` did
        let message = outcome.error.unwrap_or_else(|| lang::trans(no_response, &[]));
        toast("error", "Connection Failed", Some(&message))?;
        return Ok(());
    };
    let server_info = info.get("server_info");
    let text = |value: Option<&Value>, default: &str| {
        value
            .filter(|value| !value.is_null())
            .map_or_else(|| default.to_owned(), php_json::to_string)
    };
    let status = text(user_info.get("status"), "Unknown");
    let expires = match filled(user_info.get("exp_date")) {
        // `date('Y-m-d', (int) $exp_date)`, in the editor's timezone
        Some(expiry) => {
            let timezone = GeneralSettings::load().await?.timezone();
            laravel::time::Timestamp::from_second(php_json::int(expiry))
                .map(|at| php_date_format::format(&at.to_zoned_datetime(timezone), "Y-m-d"))
                .unwrap_or_default()
        }
        None => "Never".to_owned(),
    };
    let details = [
        format!("Status: {status}"),
        format!("Max Connections: {}", text(user_info.get("max_connections"), "?")),
        format!("Active Connections: {}", text(user_info.get("active_cons"), "0")),
        format!("Expires: {expires}"),
        format!(
            "Server: {}",
            text(server_info.and_then(|server| server.get("url")), &url)
        ),
        format!(
            "Server Time: {}",
            filled(server_info.and_then(|server| server.get("time_now")))
                .map_or_else(|| "Unknown".to_owned(), php_json::to_string)
        ),
    ]
    .join("\n");
    persistent_toast(
        if status == "Active" { "success" } else { "warning" },
        "Connection Successful",
        Some(&details),
    )?;
    Ok(())
}

/// A value PHP's `empty()` passes.
fn filled(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| php_json::truthy(value))
}
