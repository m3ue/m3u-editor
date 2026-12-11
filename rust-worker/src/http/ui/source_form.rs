//! A source's edit form (`EditPlaylist`, `PlaylistResource::getForm()`), tab by tab: General,
//! Auth, Type (with its Provider Profiles), Scheduling and Processing (in
//! `source_processing.rs`, without its Dynamic Groups yet) so far.
//! A tab or field not ported yet isn't drawn, so its fields aren't sent and its columns keep
//! their values.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::http::UploadedFile;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::validation::{Field as InputField, InvalidInput, RuleError, Sometimes, ValidationRule, invalid};
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use super::default_auth::{self, UrlSafeCredential};
use super::playlist_tabs::{self, Owner};
use super::resource::{
    Action, Choice, Field, FieldAction, Form, FormSection, FormTab, Icon, Method, Tone, fill_form, persistent_toast,
    toast,
};
use super::source_dynamic_groups as dynamic_groups;
use super::source_output as output;
use super::source_processing as processing;
use super::sources::{find, fresh_timestamp};
use super::url_rules::{UrlIsAllowed, UrlOrLocalPath};
use crate::media::vod_metadata::Xtream;
use crate::models::{MediaServerIntegration, Network, Playlist, PlaylistAuth, User};
use crate::playlist::{actions, xtream_account, xtream_connection};
use crate::proxy::playlist::Pool;
use crate::proxy::profiles::PlaylistProfile;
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
        actions: vec![
            Action::visit("view", "View Playlist", format!("/playlists/{}", playlist.id)).icon(Icon::Eye),
            super::sources::header_actions(&playlist),
        ],
        form: form(&playlist, &settings, &user).await?,
    }
    .render()
    .into_response())
}

/// The form, filled with the source's values.
async fn form(playlist: &Playlist, settings: &GeneralSettings, user: &User) -> laravel::Result<Form> {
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

    let creating = playlist.id == 0;
    let name = Field::text("name", "Name")
        .required()
        .column_span_full()
        .help("Enter the name of the playlist. Internal use only.");
    // The short URL and identifier are `hiddenOn('create')`
    let general_fields = if creating {
        vec![name]
    } else {
        vec![
            name,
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
        ]
    };
    let general = FormTab::new(
        "general",
        "General",
        vec![FormSection::new(Some("General"), general_fields).columns(3)],
    )
    .icon(Icon::Settings);

    let (auths, assigned) = auth_choices(playlist).await?;
    let auth_sections = if creating {
        vec![create_auth_section(&auths)]
    } else {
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
        ]
    };
    let auth = FormTab::new("auth", "Auth", auth_sections).icon(Icon::KeyRound);

    let types = type_tab(playlist, user).await?;
    let processing_tab = processing::tab(playlist).await?;
    let output_tab = output::tab(playlist, user, settings).await?;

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
    let primary_max_streams = PlaylistProfile::primary_for(playlist.id)
        .await?
        .and_then(|profile| profile.max_streams)
        .unwrap_or(1);
    // The repeater's cards, with each saved password so it can be revealed, as the panel did
    let additional_profiles: Vec<Value> = PlaylistProfile::query()
        .filter(PlaylistProfile::playlist_id.eq(playlist.id) & PlaylistProfile::is_primary.eq(false))
        .order_by(PlaylistProfile::priority.asc())
        .get()
        .await?
        .into_iter()
        .map(|profile| {
            json!({
                "id": profile.id,
                "name": profile.name,
                "url": profile.url,
                "username": profile.username,
                "password": profile.password,
                "max_streams": profile.max_streams,
                "priority": profile.priority,
                "enabled": profile.enabled,
            })
        })
        .collect();
    let fallback_urls: Vec<String> = crate::playlist::output::items(playlist.xtream_fallback_urls.as_ref())
        .iter()
        .map(php_json::to_string)
        .collect();
    let mut values = BTreeMap::from([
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
        ("profiles_enabled".to_owned(), json!(playlist.profiles_enabled)),
        (
            "bypass_provider_limits".to_owned(),
            json!(playlist.bypass_provider_limits),
        ),
        (
            "enable_provider_affinity".to_owned(),
            json!(playlist.enable_provider_affinity),
        ),
        // Without proxy access Redirect is the only mode, so it shows on
        (
            "profiles_redirect".to_owned(),
            json!(playlist.profiles_redirect || !super::sources::can_use_proxy(user)),
        ),
        (
            "profiles_redirect_poll_provider".to_owned(),
            json!(playlist.profiles_redirect_poll_provider),
        ),
        (
            "profiles_redirect_cache_seconds".to_owned(),
            json!(playlist.profiles_redirect_cache_seconds),
        ),
        (
            "profiles_redirect_hold_seconds".to_owned(),
            json!(playlist.profiles_redirect_hold_seconds),
        ),
        ("primary_profile_max_streams".to_owned(), json!(primary_max_streams)),
        ("additional_profiles".to_owned(), json!(additional_profiles)),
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
    values.extend(processing::values(playlist));
    values.extend(processing::rule_values(playlist));
    values.extend(processing::auto_merge_values(playlist));
    values.extend(processing::auto_add_values(playlist));
    values.extend(dynamic_groups::values(playlist));
    values.extend(output::values(playlist));
    if creating {
        // The wizard's steps: Auth comes after Type, and there's no DVR, Requests or AIOStreams
        values.extend([
            ("auth_option".to_owned(), json!("none")),
            ("existing_auth_id".to_owned(), Value::Null),
            ("auth_name".to_owned(), json!("")),
            ("auth_username".to_owned(), json!("")),
            ("auth_password".to_owned(), json!("")),
        ]);
        return Ok(Form {
            url: "/playlists".to_owned(),
            method: Method::Post,
            tabs: vec![general, types, auth, scheduling, processing_tab, output_tab],
            values,
            submit_label: "Create".to_owned(),
        });
    }
    values.extend(playlist_tabs::values(Owner::Playlist(playlist.id), playlist.aiostreams_integration_id).await?);

    Ok(Form {
        url: format!("/playlists/{}", playlist.id),
        method: Method::Put,
        tabs: [
            vec![general, auth, types, scheduling, processing_tab, output_tab],
            playlist_tabs::tabs(user, settings).await?,
        ]
        .concat(),
        values,
        submit_label: "Save changes".to_owned(),
    })
}

/// The create wizard's Auth step: no auth, one of the owner's unassigned auths, or a new one.
fn create_auth_section(unassigned: &[Choice]) -> FormSection {
    let pairs: Vec<(String, String)> = unassigned
        .iter()
        .map(|choice| (choice.value.clone(), choice.label.clone()))
        .collect();
    let creating_auth = |field: Field| field.visible_when_equals("auth_option", "create");
    FormSection::new(
        Some("Auth"),
        vec![
            Field::buttons(
                "auth_option",
                "Authentication Option",
                vec![
                    Choice::new("none", "No Authentication").icon(Icon::LockOpen),
                    Choice::new("existing", "Use Existing Auth").icon(Icon::KeyRound),
                    Choice::new("create", "Create New Auth").icon(Icon::Plus),
                ],
            )
            .default("none")
            .column_span_full(),
            Field::select("existing_auth_id", "Select Existing Auth", pairs)
                .placeholder("Select an auth to assign")
                .help("Only unassigned auths are available. Each auth can only be assigned to one playlist at a time.")
                .column_span_full()
                .visible_when_equals("auth_option", "existing"),
            creating_auth(
                Field::text("auth_name", "Auth Name")
                    .required()
                    .placeholder("Auth for My Playlist")
                    .help("Internal name for this authentication.")
                    .column_span_full(),
            ),
            creating_auth(
                Field::text("auth_username", "Username")
                    .required()
                    .help("Username for playlist access."),
            ),
            creating_auth(
                Field::password("auth_password", "Password")
                    .required()
                    .help("Password for playlist access."),
            ),
        ],
    )
    .description("Add or create additional authentication methods for this playlist.")
    .columns(2)
}

/// The Type tab: an M3U URL or file, or an Xtream account (its URL and failover URLs, its
/// credentials and what it imports), then the request settings.
async fn type_tab(playlist: &Playlist, user: &User) -> laravel::Result<FormTab> {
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
                        format!("{}/test-xtream", super::sources::record_path(playlist)),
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

    Ok(FormTab::new(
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
                                format!("{}/test-fallback-url", super::sources::record_path(playlist)),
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
        ]
        .into_iter()
        .chain(profiles_sections(playlist, user).await?)
        .collect(),
    )
    .icon(Icon::FileText))
}

/// Type's Provider Profiles (`Section::make('Provider Profiles')`): the pool's switches,
/// Redirect mode's settings, the primary account and the additional ones, and the pool's
/// status. A network's playlist has none.
async fn profiles_sections(playlist: &Playlist, user: &User) -> laravel::Result<Vec<FormSection>> {
    if playlist.is_network_playlist {
        return Ok(Vec::new());
    }
    let proxy = super::sources::can_use_proxy(user);
    let xtream_only = |field: Field| field.visible_when_equals("xtream", "1");
    let m3u_only = |field: Field| field.visible_when_equals("xtream", "0");
    let description = if playlist.xtream {
        "Pool multiple Xtream accounts from this provider to increase concurrent stream capacity."
    } else {
        "Pool multiple accounts from this provider under one M3U playlist. Channels and groups sync from the primary account; each additional profile's credentials are swapped into the stream URL when a stream starts."
    };

    let switches = FormSection::new(
        Some("Provider Profiles"),
        vec![
            Field::toggle("profiles_enabled", "Enable Provider Profiles").column_span_full().help(if proxy {
                "NOTE: When enabled, proxy mode is required for accurate connection tracking, unless Redirect mode is used."
            } else {
                "The proxy is not available to you, so Provider Profiles redirect players straight to the provider."
            }),
            Field::toggle("bypass_provider_limits", "Bypass Provider Connection Limits")
                .visible_when("profiles_enabled")
                .hint("Only the \"Available Streams\" setting (Output tab) will determine when 503 errors are returned. Enable this if you use stream pooling or if your provider allows more connections than reported.")
                .help("When enabled, the proxy will attempt to start streams even if the provider's reported connection limit has been reached."),
            Field::toggle("enable_provider_affinity", "Enable Provider Affinity")
                .visible_when("profiles_enabled")
                .hint("When enabled, the proxy will remember which provider profile a client was assigned to and prefer it on subsequent requests. This prevents unnecessary profile switches during channel changes.")
                .help("Remember which provider profile a client was assigned to and prefer it on subsequent requests."),
            // Without proxy access Redirect is the only mode that pools accounts
            Field::toggle("profiles_redirect", "Redirect Players to Provider")
                .visible_when("profiles_enabled")
                .disabled(!proxy)
                .hint("Instead of proxying, send each player straight to the provider using an account with a free slot. Streams do not pass through this server.")
                .help("Players connect to the provider directly. Stream proxy features (transcoding, sharing one connection between viewers, stopping the oldest stream) are not available."),
            Field::callout(
                "provider_limits_warning",
                Some("Provider Limits Warning"),
                "Provider connection limits will not be enforced. If the provider strictly enforces its limit, streams may fail at the provider level rather than being blocked by the proxy.",
                Tone::Warning,
            )
            .column_span_full()
            .visible_when("profiles_enabled")
            .visible_when("bypass_provider_limits"),
        ],
    )
    .description(description)
    .columns(3);

    let redirect = FormSection::new(
        Some("Redirect Mode"),
        vec![
            xtream_only(Field::toggle("profiles_redirect_poll_provider", "Poll Provider for Active Connections"))
                .on()
                .hint("Ask each account how many streams it is using before picking one. When off, every redirect counts as a busy stream for the hold time instead.")
                .help("Most accurate, but depends on the provider reporting active connections correctly."),
            xtream_only(Field::number("profiles_redirect_cache_seconds", "Provider Count Cache (seconds)", Some(1), Some(300)))
                .visible_when("profiles_redirect_poll_provider")
                .required()
                .default("10")
                .placeholder("10")
                .help("How long a provider's active connection count is reused before asking again."),
            Field::number("profiles_redirect_hold_seconds", "Connection Hold (seconds)", Some(1), Some(86400))
                .hidden_when_all(&[("xtream", json!("1")), ("profiles_redirect_poll_provider", json!(true))])
                .required()
                .default("3600")
                .placeholder("3600")
                .help("How long each redirect counts as a busy stream. A new stream from the same player replaces its previous one."),
            Field::callout(
                "redirect_mode_warning",
                Some("Redirect Mode Warning"),
                "Players receive the provider account's username and password in the stream URL, and the provider sees each account used from your viewers' own IP addresses. Some providers ban accounts that are shared this way.",
                Tone::Warning,
            )
            .column_span_full(),
        ],
    )
    .columns(3)
    .visible_when_equals("profiles_enabled", true)
    .visible_when_equals("profiles_redirect", true);

    let primary_profile = PlaylistProfile::primary_for(playlist.id).await?;
    let primary = FormSection::new(
        Some("Primary Profile"),
        vec![
            xtream_only(Field::callout(
                "primary_account_xtream",
                Some("Primary Account"),
                describe_xtream_primary(playlist, primary_profile.as_ref()),
                Tone::Info,
            ))
            .column_span_full(),
            m3u_only(Field::callout(
                "primary_account_m3u",
                Some("Primary Account"),
                describe_m3u_primary(playlist, primary_profile.as_ref()),
                Tone::Info,
            ))
            .column_span_full(),
            m3u_only(Field::number(
                "primary_profile_max_streams",
                "Primary Max Streams",
                Some(1),
                None,
            ))
            .default("1")
            .help(
                "Concurrent streams this account allows. M3U providers cannot be queried for this, so set it manually.",
            ),
            xtream_only(Field::buttons_row(
                "primary_profile_actions",
                vec![
                    FieldAction::new(
                        "test_primary_profile",
                        "Test Primary",
                        format!("{}/test-primary-profile", super::sources::record_path(playlist)),
                    )
                    .icon(Icon::Signal)
                    .tooltip("Test primary account credentials and detect max connections")
                    .sends(&[
                        "xtream_url",
                        "xtream_username",
                        "xtream_password",
                        "user_agent",
                        "disable_ssl_verification",
                    ]),
                ],
            )),
        ],
    )
    .columns(2)
    .visible_when_equals("profiles_enabled", true);

    let next_priority = PlaylistProfile::query()
        .filter(PlaylistProfile::playlist_id.eq(playlist.id))
        .get()
        .await?
        .iter()
        .filter_map(|profile| profile.priority)
        .max()
        .unwrap_or(0)
        + 1;
    let url_placeholder = playlist
        .config("url")
        .map(php_json::to_string)
        .or_else(|| primary_profile.as_ref().and_then(|profile| profile.url.clone()))
        .unwrap_or_else(|| "http://provider.com:port".to_owned());
    let additional = FormSection::new(
        Some("Additional Profiles"),
        vec![
            Field::repeater(
                "additional_profiles",
                "Additional Profiles",
                vec![
                    Field::text("name", "Profile Name").placeholder("Backup Account").column_span(2),
                    xtream_only(Field::text("url", "Provider URL"))
                        .placeholder(&url_placeholder)
                        .column_span(2)
                        .help("Leave blank to use the same provider as the primary account."),
                    m3u_only(Field::text("url", "Provider URL or M3U URL"))
                        .placeholder(&url_placeholder)
                        .column_span(2)
                        .help("Leave blank to use the same provider as the primary account. You can also paste this account's full M3U URL and its username and password will be filled in automatically."),
                    Field::text("username", "Username"),
                    Field::password("password", "Password"),
                    xtream_only(Field::number("max_streams", "Max Streams", Some(1), None))
                        .help("Use \"Test\" to auto-detect from provider."),
                    m3u_only(Field::number("max_streams", "Max Streams", Some(1), None))
                        .help("Concurrent streams this account allows."),
                    Field::number("priority", "Priority", None, None).help("Lower = tried first"),
                    Field::toggle("enabled", "Enabled").on(),
                ],
                4,
            )
            .column_span_full()
            .repeater_items(
                "Add Profile",
                &["name", "username"],
                "New Profile",
                BTreeMap::from([
                    ("max_streams".to_owned(), json!(1)),
                    ("priority".to_owned(), json!(next_priority)),
                    ("enabled".to_owned(), json!(true)),
                ]),
            )
            .item_action(
                // M3U providers expose no account API to test against
                FieldAction::new("test_profile", "Test", format!("{}/test-profile", super::sources::record_path(playlist)))
                    .icon(Icon::Signal)
                    .tooltip("Test credentials and auto-detect max connections")
                    .sends(&["user_agent", "disable_ssl_verification"])
                    .visible_when_equals("xtream", "1"),
            ),
            Field::callout("pool_status", Some("Pool Status"), pool_status(playlist).await?, Tone::Info).column_span_full(),
        ],
    )
    .visible_when_equals("profiles_enabled", true);

    Ok(vec![switches, redirect, primary, additional])
}

/// The Xtream primary account's callout.
fn describe_xtream_primary(playlist: &Playlist, primary: Option<&PlaylistProfile>) -> String {
    if !playlist.xtream_config.as_ref().is_some_and(php_json::truthy) {
        return "Configure Xtream credentials above first.".to_owned();
    }
    let username = playlist
        .config("username")
        .filter(|username| !username.is_null())
        .map_or_else(|| "Unknown".to_owned(), php_json::to_string);
    match primary {
        Some(profile) => format!(
            "Username: {username} | Max Streams: {} (Provider: {})",
            profile.max_streams.unwrap_or(1),
            profile
                .provider_info
                .as_ref()
                .and_then(|info| info.get("user_info"))
                .and_then(|info| info.get("max_connections"))
                .filter(|max| !max.is_null())
                .map_or_else(|| "Unknown".to_owned(), php_json::to_string)
        ),
        None => format!("Username: {username} (Profile will be created when saved)"),
    }
}

/// `describeM3uPrimaryProfile()`, from the saved M3U URL.
fn describe_m3u_primary(playlist: &Playlist, primary: Option<&PlaylistProfile>) -> String {
    if let Some(profile) = primary {
        let credentials = match profile
            .username
            .as_deref()
            .filter(|username| !username.trim().is_empty())
        {
            Some(username) => format!("Username: {username}"),
            None => "Credentials: parsed from each stream URL (none found in the M3U URL)".to_owned(),
        };
        return format!("{credentials} | Max Streams: {}", profile.max_streams.unwrap_or(1));
    }
    match PlaylistProfile::parse_m3u_url_credentials(playlist.url.as_deref()) {
        Some(account) => format!("Username: {} (Profile will be created when saved)", account.username),
        None => "No credentials found in the M3U URL; they will be parsed from each stream URL instead (Profile will be created when saved)".to_owned(),
    }
}

/// The Pool Status callout (`ProfileService::getPoolStatus()`): the totals, then each
/// profile's streams. An Xtream primary not created yet counts from the playlist's status.
async fn pool_status(playlist: &Playlist) -> laravel::Result<String> {
    if !playlist.profiles_enabled {
        return Ok("Enable profiles to see pool status.".to_owned());
    }
    let profiles = PlaylistProfile::query()
        .filter(PlaylistProfile::playlist_id.eq(playlist.id))
        .order_by(PlaylistProfile::id.asc())
        .get()
        .await?;
    let counts = match Pool::query().find(playlist.id).await? {
        Some(pool) => crate::proxy::profiles::pool_counts(&pool, &profiles).await,
        None => Default::default(),
    };
    let (mut capacity, mut active) = (0, 0);
    let mut lines = Vec::new();
    if !profiles.iter().any(|profile| profile.is_primary) && playlist.xtream {
        let user_info = playlist
            .xtream_status
            .as_ref()
            .and_then(|status| status.get("user_info"));
        let field = |key: &str, default: i64| {
            user_info
                .and_then(|info| info.get(key))
                .filter(|value| !value.is_null())
                .map_or(default, php_json::int)
        };
        let (max, streams) = (field("max_connections", 1), field("active_cons", 0));
        capacity += max;
        active += streams;
        lines.push(format!("✓ ⭐ Primary: {streams}/{max} streams"));
    }
    for profile in &profiles {
        let max = profile.effective_max_streams().await;
        let streams = counts.get(&profile.id.to_string()).copied().unwrap_or(0);
        if profile.enabled {
            capacity += max;
            active += streams;
        }
        let name = if profile.is_primary {
            "⭐ Primary".to_owned()
        } else {
            profile
                .name
                .clone()
                .unwrap_or_else(|| format!("Profile #{}", profile.id))
        };
        let icon = if profile.enabled { "✓" } else { "✗" };
        lines.push(format!("{icon} {name}: {streams}/{max} streams"));
    }
    let mut text = format!(
        "Total: {active}/{capacity} active | {} available",
        (capacity - active).max(0)
    );
    for line in lines {
        text.push('\n');
        text.push_str(&line);
    }
    Ok(text)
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
pub(super) struct Cron;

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
    #[validate(required, label = "Name")]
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
    profiles_enabled: Sometimes<bool>,
    bypass_provider_limits: Sometimes<bool>,
    enable_provider_affinity: Sometimes<bool>,
    profiles_redirect: Sometimes<bool>,
    profiles_redirect_poll_provider: Sometimes<bool>,
    #[validate(required, min_value(1), max_value(300), label = "Provider Count Cache (seconds)")]
    profiles_redirect_cache_seconds: Sometimes<i32>,
    #[validate(required, min_value(1), max_value(86400), label = "Connection Hold (seconds)")]
    profiles_redirect_hold_seconds: Sometimes<i32>,
    #[validate(min_value(1), label = "Primary Max Streams")]
    primary_profile_max_streams: Sometimes<Option<i64>>,
    additional_profiles: Sometimes<Vec<ProfileItem>>,
    // The Processing tab's import preferences, merged into `import_prefs`
    import_via_category: Sometimes<bool>,
    preprocess: Sometimes<bool>,
    use_regex: Sometimes<bool>,
    channel_default_mapping_enabled: Sometimes<bool>,
    channel_default_merge_enabled: Sometimes<bool>,
    channel_default_probe_enabled: Sometimes<bool>,
    vod_channel_default_merge_enabled: Sometimes<bool>,
    selected_groups: Sometimes<Vec<String>>,
    #[validate(processing::ValidRegexWhenToggled)]
    included_group_prefixes: Sometimes<Vec<String>>,
    selected_vod_groups: Sometimes<Vec<String>>,
    #[validate(processing::ValidRegexWhenToggled)]
    included_vod_group_prefixes: Sometimes<Vec<String>>,
    selected_categories: Sometimes<Vec<String>>,
    #[validate(processing::ValidRegexWhenToggled)]
    included_category_prefixes: Sometimes<Vec<String>>,
    ignored_file_types: Sometimes<Vec<String>>,
    // And its columns
    auto_probe_streams: Sometimes<bool>,
    auto_probe_streams_only_unprobed: Sometimes<bool>,
    auto_probe_streams_include_disabled: Sometimes<bool>,
    auto_probe_vod_streams: Sometimes<bool>,
    auto_probe_vod_streams_only_unprobed: Sometimes<bool>,
    auto_probe_vod_streams_include_disabled: Sometimes<bool>,
    #[validate(required, min_value(0), max_value(365), label = "Retry failed probes after (days)")]
    auto_probe_vod_streams_retry_failed_days: Sometimes<i16>,
    #[validate(
        required,
        min_value(0),
        max_value(100),
        label = "Pause probing when failures exceed (%)"
    )]
    auto_probe_vod_streams_failure_threshold: Sometimes<i16>,
    #[validate(required, one_of("all", "season", "series"), label = "Series episodes to probe")]
    auto_probe_series_scope: Sometimes<String>,
    probe_use_batching: Sometimes<bool>,
    #[validate(required, min_value(5), max_value(60), label = "Probe timeout (seconds)")]
    probe_timeout: Sometimes<i16>,
    enable_channels: Sometimes<bool>,
    enable_vod_channels: Sometimes<bool>,
    enable_series: Sometimes<bool>,
    auto_fetch_series_metadata: Sometimes<bool>,
    auto_sync_series_stream_files: Sometimes<bool>,
    include_series_in_m3u: Sometimes<bool>,
    preserve_series_metadata: Sometimes<bool>,
    auto_fetch_vod_metadata: Sometimes<bool>,
    auto_sync_vod_stream_files: Sometimes<bool>,
    include_vod_in_m3u: Sometimes<bool>,
    preserve_vod_metadata: Sometimes<bool>,
    prefer_media_server_sources: Sometimes<bool>,
    url_find_replace_rules: Sometimes<Vec<processing::UrlRule>>,
    find_replace_rules: Sometimes<Vec<processing::FindReplaceRule>>,
    channel_enable_rules: Sometimes<Vec<processing::EnableRule>>,
    sort_alpha_config: Sometimes<Vec<processing::SortConfig>>,
    // Auto-Merge: its columns, and `auto_merge_config`'s keys
    auto_merge_channels_enabled: Sometimes<bool>,
    auto_merge_deactivate_failover: Sometimes<bool>,
    merge_vod: Sometimes<bool>,
    merge_series: Sometimes<bool>,
    check_resolution: Sometimes<bool>,
    force_complete_remerge: Sometimes<bool>,
    new_channels_only: Sometimes<bool>,
    prefer_catchup_as_primary: Sometimes<bool>,
    exclude_disabled_groups: Sometimes<bool>,
    scrubber_aware_master_selection: Sometimes<bool>,
    fallback_name_matching_enabled: Sometimes<bool>,
    preferred_playlist_id: Sometimes<Option<String>>,
    failover_playlists: Sometimes<Vec<processing::FailoverPlaylist>>,
    #[validate(required, one_of("stream_id", "tmdb_id"), label = "VOD Merge key")]
    merge_key: Sometimes<String>,
    regex_patterns: Sometimes<Vec<String>>,
    #[validate(
        required,
        one_of("normalized_name", "alias_rules", "normalized_name_and_alias_rules"),
        label = "Fallback match mode"
    )]
    fallback_name_matching_mode: Sometimes<String>,
    fallback_alias_rules: Sometimes<Vec<processing::AliasGroup>>,
    #[validate(one_of("hevc", "h264"), label = "Preferred Codec")]
    prefer_codec: Sometimes<Option<String>>,
    priority_keywords: Sometimes<Vec<String>>,
    group_priorities: Sometimes<Vec<processing::GroupPriority>>,
    priority_attributes: Sometimes<Vec<processing::PriorityAttribute>>,
    auto_sync_to_custom_config: Sometimes<Vec<processing::AutoAddRule>>,
    reclassify_vod_groups_to_tmdb_genres: Sometimes<bool>,
    reclassify_series_categories_to_tmdb_genres: Sometimes<bool>,
    dynamic_groups_config: Sometimes<Vec<dynamic_groups::DynamicGroupRule>>,
}

/// The Auto-Add rules: groups picked unless a rule takes the new ones, a group named for the
/// assignment that needs one, and their custom playlist, groups and channels the user's own
/// and the source's (the selects offered only those).
async fn check_auto_add(input: &SourceForm, playlist: &Playlist) -> laravel::Result<()> {
    let Sometimes::Present(rules) = &input.auto_sync_to_custom_config else {
        return Ok(());
    };
    let required = |label: &str| {
        lang::trans(
            "The :attribute field is required.",
            &[("attribute", &lang::trans(label, &[]))],
        )
    };
    let invalid_choice = |label: &str| {
        lang::trans(
            "The selected :attribute is invalid.",
            &[("attribute", &lang::trans(label, &[]))],
        )
    };
    let user_id = playlist.user_id.unwrap_or_default();
    // Every rule's problems at once, as the panel showed them
    let mut errors = InvalidInput::new();
    for (index, rule) in rules.iter().enumerate() {
        let path = |field: &str| format!("auto_sync_to_custom_config.{index}.{field}");
        let picked = |values: &Option<Vec<String>>| -> Vec<i64> {
            values.iter().flatten().filter_map(|value| value.parse().ok()).collect()
        };
        let groups = picked(&rule.groups);
        if !rule.new_only() && groups.is_empty() {
            errors.add(path("groups"), required("Groups"));
        }
        let blank = |value: &Option<String>| value.as_deref().is_none_or(str::is_empty);
        match rule.mode.as_deref() {
            Some("select") if blank(&rule.category) => {
                errors.add(path("category"), required("Select Group"));
            }
            Some("create") if blank(&rule.new_category) => {
                errors.add(path("new_category"), required("New Group Name"));
            }
            _ => {}
        }
        if let Some(id) = rule.custom_playlist_id.as_deref().filter(|id| !id.is_empty()) {
            let owned = match id.parse::<i64>() {
                Ok(id) => {
                    db::table("custom_playlists")
                        .filter(col("id").eq(id) & col("user_id").eq(user_id))
                        .exists()
                        .await?
                }
                Err(_) => false,
            };
            if !owned {
                errors.add(path("custom_playlist_id"), invalid_choice("Custom Playlist"));
            }
        }
        if !rule.new_only() && !groups.is_empty() {
            let table = if rule.r#type.as_deref() == Some("series_categories") {
                "categories"
            } else {
                "groups"
            };
            let found = db::table(table)
                .filter(col("id").is_in(groups.clone()) & col("playlist_id").eq(playlist.id))
                .count()
                .await?;
            if usize::try_from(found).unwrap_or_default() != groups.len() {
                errors.add(path("groups"), invalid_choice("Groups"));
            }
        }
        let channels = picked(&rule.channels);
        if !channels.is_empty() {
            let found = db::table("channels")
                .filter(col("id").is_in(channels.clone()) & col("playlist_id").eq(playlist.id))
                .count()
                .await?;
            if usize::try_from(found).unwrap_or_default() != channels.len() {
                errors.add(path("channels"), invalid_choice("Limit to Channels"));
            }
        }
    }
    if !errors.is_empty() {
        return Err(errors.into());
    }
    Ok(())
}

/// Auto-Merge's playlists and groups are the user's own (the selects offered only those), and
/// a failover playlist or priority attribute is listed once (`distinct()`).
async fn check_auto_merge(input: &SourceForm, user_id: i64) -> laravel::Result<()> {
    let playlists: Vec<String> = processing::merge_playlist_choices(Some(user_id))
        .await?
        .into_iter()
        .map(|choice| choice.value)
        .collect();
    if let Sometimes::Present(Some(id)) = &input.preferred_playlist_id
        && !id.is_empty()
        && !playlists.contains(id)
    {
        invalid!(preferred_playlist_id => lang::trans("The selected :attribute is invalid.", &[("attribute", &lang::trans("Preferred Playlist (optional)", &[]))]));
    }
    if let Sometimes::Present(items) = &input.failover_playlists {
        let mut seen = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let Some(id) = item.playlist_failover_id.as_ref() else {
                continue;
            };
            let attribute = lang::trans("Failover Playlist", &[]);
            if !playlists.contains(id) {
                invalid!(format!("failover_playlists.{index}.playlist_failover_id") => lang::trans("The selected :attribute is invalid.", &[("attribute", &attribute)]));
            }
            if seen.contains(&id) {
                invalid!(format!("failover_playlists.{index}.playlist_failover_id") => lang::trans("The :attribute field has a duplicate value.", &[("attribute", &attribute)]));
            }
            seen.push(id);
        }
    }
    if let Sometimes::Present(items) = &input.group_priorities {
        for (index, item) in items.iter().enumerate() {
            let Some(id) = item.group_id.as_deref() else {
                continue;
            };
            let owned = match id.parse::<i64>() {
                Ok(id) => {
                    db::table("groups")
                        .filter(col("id").eq(id) & col("user_id").eq(user_id))
                        .exists()
                        .await?
                }
                Err(_) => false,
            };
            if !owned {
                invalid!(format!("group_priorities.{index}.group_id") => lang::trans("The selected :attribute is invalid.", &[("attribute", &lang::trans("Group", &[]))]));
            }
        }
    }
    if let Sometimes::Present(items) = &input.priority_attributes {
        let attributes: Vec<_> = items.iter().map(processing::PriorityAttribute::value).collect();
        for (index, attribute) in attributes.iter().enumerate() {
            if attribute.is_some() && attributes[..index].contains(attribute) {
                invalid!(format!("priority_attributes.{index}.attribute") => lang::trans("The :attribute field has a duplicate value.", &[("attribute", &lang::trans("Attribute", &[]))]));
            }
        }
    }
    Ok(())
}

/// The Processing tab's fields onto the source: its import preferences merged into
/// `import_prefs` (keeping the keys it doesn't edit), its columns, and its rules in their order.
fn apply_processing(input: &SourceForm, after: &mut Playlist) {
    let toggles = [
        ("import_via_category", &input.import_via_category),
        ("preprocess", &input.preprocess),
        ("use_regex", &input.use_regex),
        (
            "channel_default_mapping_enabled",
            &input.channel_default_mapping_enabled,
        ),
        ("channel_default_merge_enabled", &input.channel_default_merge_enabled),
        ("channel_default_probe_enabled", &input.channel_default_probe_enabled),
        (
            "vod_channel_default_merge_enabled",
            &input.vod_channel_default_merge_enabled,
        ),
    ];
    let lists = [
        ("selected_groups", &input.selected_groups),
        ("included_group_prefixes", &input.included_group_prefixes),
        ("selected_vod_groups", &input.selected_vod_groups),
        ("included_vod_group_prefixes", &input.included_vod_group_prefixes),
        ("selected_categories", &input.selected_categories),
        ("included_category_prefixes", &input.included_category_prefixes),
        ("ignored_file_types", &input.ignored_file_types),
    ];
    let mut prefs = after
        .import_prefs
        .clone()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let mut prefs_changed = false;
    for (key, value) in toggles {
        if let Sometimes::Present(value) = value {
            prefs[key] = json!(value);
            prefs_changed = true;
        }
    }
    for (key, value) in lists {
        if let Sometimes::Present(items) = value {
            // A selection holds each name once, as the panel stored it
            let mut unique: Vec<&String> = Vec::with_capacity(items.len());
            for item in items {
                if !unique.contains(&item) {
                    unique.push(item);
                }
            }
            prefs[key] = json!(unique);
            prefs_changed = true;
        }
    }
    if prefs_changed {
        after.import_prefs = Some(prefs);
    }

    for (present, column) in [
        (&input.auto_probe_streams, &mut after.auto_probe_streams),
        (
            &input.auto_probe_streams_only_unprobed,
            &mut after.auto_probe_streams_only_unprobed,
        ),
        (
            &input.auto_probe_streams_include_disabled,
            &mut after.auto_probe_streams_include_disabled,
        ),
        (&input.auto_probe_vod_streams, &mut after.auto_probe_vod_streams),
        (
            &input.auto_probe_vod_streams_only_unprobed,
            &mut after.auto_probe_vod_streams_only_unprobed,
        ),
        (
            &input.auto_probe_vod_streams_include_disabled,
            &mut after.auto_probe_vod_streams_include_disabled,
        ),
        (&input.probe_use_batching, &mut after.probe_use_batching),
        (&input.enable_channels, &mut after.enable_channels),
        (&input.enable_vod_channels, &mut after.enable_vod_channels),
        (&input.enable_series, &mut after.enable_series),
        (
            &input.auto_sync_series_stream_files,
            &mut after.auto_sync_series_stream_files,
        ),
        (&input.preserve_series_metadata, &mut after.preserve_series_metadata),
        (&input.auto_fetch_vod_metadata, &mut after.auto_fetch_vod_metadata),
        (&input.auto_sync_vod_stream_files, &mut after.auto_sync_vod_stream_files),
        (&input.preserve_vod_metadata, &mut after.preserve_vod_metadata),
        (
            &input.prefer_media_server_sources,
            &mut after.prefer_media_server_sources,
        ),
    ] {
        if let Sometimes::Present(value) = present {
            *column = *value;
        }
    }
    for (present, column) in [
        (&input.auto_fetch_series_metadata, &mut after.auto_fetch_series_metadata),
        (&input.include_series_in_m3u, &mut after.include_series_in_m3u),
        (&input.include_vod_in_m3u, &mut after.include_vod_in_m3u),
    ] {
        if let Sometimes::Present(value) = present {
            *column = Some(*value);
        }
    }
    for (present, column) in [
        (
            &input.auto_probe_vod_streams_retry_failed_days,
            &mut after.auto_probe_vod_streams_retry_failed_days,
        ),
        (
            &input.auto_probe_vod_streams_failure_threshold,
            &mut after.auto_probe_vod_streams_failure_threshold,
        ),
        (&input.probe_timeout, &mut after.probe_timeout),
    ] {
        if let Sometimes::Present(value) = present {
            *column = *value;
        }
    }
    if let Sometimes::Present(scope) = &input.auto_probe_series_scope {
        after.auto_probe_series_scope = scope.clone();
    }
    // Auto-Merge's columns, and its settings merged into `auto_merge_config` (keeping the rest)
    if let Sometimes::Present(enabled) = input.auto_merge_channels_enabled {
        after.auto_merge_channels_enabled = enabled;
    }
    if let Sometimes::Present(deactivate) = input.auto_merge_deactivate_failover {
        after.auto_merge_deactivate_failover = deactivate;
    }
    let mut config = after
        .auto_merge_config
        .clone()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let mut config_changed = false;
    let mut set = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            config[key] = value;
            config_changed = true;
        }
    };
    for (key, toggle) in [
        ("merge_vod", &input.merge_vod),
        ("merge_series", &input.merge_series),
        ("check_resolution", &input.check_resolution),
        ("force_complete_remerge", &input.force_complete_remerge),
        ("new_channels_only", &input.new_channels_only),
        ("prefer_catchup_as_primary", &input.prefer_catchup_as_primary),
        ("exclude_disabled_groups", &input.exclude_disabled_groups),
        (
            "scrubber_aware_master_selection",
            &input.scrubber_aware_master_selection,
        ),
        ("fallback_name_matching_enabled", &input.fallback_name_matching_enabled),
    ] {
        set(key, toggle.present().map(|value| json!(value)));
    }
    // An optional select left empty is null
    let chosen = |value: &Option<String>| value.as_deref().filter(|value| !value.is_empty()).map(str::to_owned);
    set(
        "preferred_playlist_id",
        input
            .preferred_playlist_id
            .present()
            .map(|id| json!(chosen(id).and_then(|id| id.parse::<i64>().ok()))),
    );
    set(
        "prefer_codec",
        input.prefer_codec.present().map(|codec| json!(chosen(codec))),
    );
    set("merge_key", input.merge_key.present().map(|key| json!(key)));
    set(
        "fallback_name_matching_mode",
        input.fallback_name_matching_mode.present().map(|mode| json!(mode)),
    );
    set(
        "regex_patterns",
        input.regex_patterns.present().map(|patterns| json!(patterns)),
    );
    set(
        "priority_keywords",
        input.priority_keywords.present().map(|keywords| json!(keywords)),
    );
    set(
        "failover_playlists",
        input
            .failover_playlists
            .present()
            .map(|items| processing::failover_playlists(items)),
    );
    set(
        "fallback_alias_rules",
        input
            .fallback_alias_rules
            .present()
            .map(|items| processing::alias_groups(items)),
    );
    set(
        "group_priorities",
        input
            .group_priorities
            .present()
            .map(|items| processing::group_priorities(items)),
    );
    set(
        "priority_attributes",
        input
            .priority_attributes
            .present()
            .map(|items| processing::priority_attributes(items)),
    );
    if config_changed {
        after.auto_merge_config = Some(config);
    }
    if let Sometimes::Present(rules) = &input.auto_sync_to_custom_config {
        after.auto_sync_to_custom_config = Some(processing::auto_add_rules(rules));
    }
    // The rule repeaters, in their order
    if let Sometimes::Present(rules) = &input.url_find_replace_rules {
        after.url_find_replace_rules = Some(processing::url_rules(rules));
    }
    if let Sometimes::Present(rules) = &input.find_replace_rules {
        after.find_replace_rules = Some(processing::find_replace_rules(rules));
    }
    if let Sometimes::Present(rules) = &input.channel_enable_rules {
        after.channel_enable_rules = Some(processing::enable_rules(rules));
    }
    if let Sometimes::Present(configs) = &input.sort_alpha_config {
        after.sort_alpha_config = Some(processing::sort_configs(configs));
    }
}

/// Save the form (`$playlist->update($data)`).
/// The form's values onto a copy of the playlist (a blank one, creating), once every check
/// passes: nothing is saved yet.
async fn prepare(user: &User, playlist: &Playlist, request: &Request) -> laravel::Result<Prepared> {
    let input: SourceForm = request.validate().await?;
    let output_input: output::OutputForm = request.validate().await?;
    let tabs_input: playlist_tabs::PlaylistTabsForm = request.validate().await?;

    check_auto_merge(&input, user.id).await?;
    check_auto_add(&input, playlist).await?;
    let mut after = playlist.clone();
    apply_processing(&input, &mut after);
    if let Sometimes::Present(rules) = &input.dynamic_groups_config {
        dynamic_groups::check(rules)?;
        after.dynamic_groups_config = Some(dynamic_groups::stored(rules).await?);
    }
    output::apply(output_input, user, &mut after).await?;
    if let Some(integration) = tabs_input.check(user).await? {
        after.aiostreams_integration_id = integration;
    }
    for (present, column) in [
        (
            &input.reclassify_vod_groups_to_tmdb_genres,
            &mut after.reclassify_vod_groups_to_tmdb_genres,
        ),
        (
            &input.reclassify_series_categories_to_tmdb_genres,
            &mut after.reclassify_series_categories_to_tmdb_genres,
        ),
    ] {
        if let Sometimes::Present(value) = present {
            *column = *value;
        }
    }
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
    // Provider Profiles' switches. Without proxy access Redirect is forced on (the panel's
    // disabled toggle dehydrated as on), and switching profiles on (or Redirect) sets the
    // proxy to the other mode, as the toggles' `afterStateUpdated` did
    let proxy = super::sources::can_use_proxy(user);
    for (present, column) in [
        (&input.profiles_enabled, &mut after.profiles_enabled),
        (&input.bypass_provider_limits, &mut after.bypass_provider_limits),
        (&input.enable_provider_affinity, &mut after.enable_provider_affinity),
        (&input.profiles_redirect, &mut after.profiles_redirect),
        (
            &input.profiles_redirect_poll_provider,
            &mut after.profiles_redirect_poll_provider,
        ),
    ] {
        if let Sometimes::Present(value) = present {
            *column = *value;
        }
    }
    if !proxy && input.profiles_redirect.present().is_some() {
        after.profiles_redirect = true;
    }
    if let Sometimes::Present(seconds) = input.profiles_redirect_cache_seconds {
        after.profiles_redirect_cache_seconds = seconds;
    }
    if let Sometimes::Present(seconds) = input.profiles_redirect_hold_seconds {
        after.profiles_redirect_hold_seconds = seconds;
    }
    if input.profiles_enabled.present() == Some(&true) {
        let token = crate::config::editor().m3u_proxy_token.clone().unwrap_or_default();
        if !after.profiles_redirect && token.trim().is_empty() {
            invalid!(profiles_enabled => lang::trans(
                "Provider Profiles require the m3u-proxy to be configured. Please ensure M3U_PROXY_TOKEN is set.",
                &[],
            ));
        }
        if !playlist.profiles_enabled || playlist.profiles_redirect != after.profiles_redirect {
            after.enable_proxy = !after.profiles_redirect;
        }
    }
    // The additional profiles' credentials: required unless an M3U URL carries them, and a
    // saved profile's password stays when left blank
    if let Sometimes::Present(items) = &input.additional_profiles {
        for (index, item) in items.iter().enumerate() {
            let needs_credentials =
                after.xtream || PlaylistProfile::parse_m3u_url_credentials(item.url.as_deref()).is_none();
            if needs_credentials && blank(&item.username) {
                invalid!(format!("additional_profiles.{index}.username") => lang::trans("The :attribute field is required.", &[("attribute", &lang::trans("Username", &[]))]));
            }
            if needs_credentials && item.id.is_none() && blank(&item.password) {
                invalid!(format!("additional_profiles.{index}.password") => lang::trans("The :attribute field is required.", &[("attribute", &lang::trans("Password", &[]))]));
            }
        }
    }
    Ok(Prepared {
        after,
        assigned_auth_ids: input.assigned_auth_ids,
        additional_profiles: input.additional_profiles,
        primary_profile_max_streams: input.primary_profile_max_streams,
        tabs: tabs_input,
    })
}

/// A prepared save: the playlist as it will be saved, and what's saved beside it.
struct Prepared {
    after: Playlist,
    assigned_auth_ids: Sometimes<Vec<String>>,
    additional_profiles: Sometimes<Vec<ProfileItem>>,
    primary_profile_max_streams: Sometimes<Option<i64>>,
    tabs: playlist_tabs::PlaylistTabsForm,
}

pub async fn update(user: Authenticated<User>, Params(id): Params<i64>, request: Request) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    let Prepared {
        after,
        assigned_auth_ids: picked_auths,
        additional_profiles,
        primary_profile_max_streams,
        tabs: tabs_input,
    } = prepare(&user, &playlist, &request).await?;
    let now = fresh_timestamp().await?;
    // "Assigned Auths" (saved directly, not a column): only those the field offered
    if let Sometimes::Present(picked) = picked_auths {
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
    // The repeater's relationship, then `afterSave()`'s M3U primary profile
    if let Sometimes::Present(items) = additional_profiles {
        save_additional_profiles(&after, items, now).await?;
    }
    let primary_max = match primary_profile_max_streams {
        Sometimes::Present(max) => max,
        Sometimes::Missing => None,
    };
    crate::playlist::profiles::ensure_m3u_primary_profile(&after, primary_max).await?;
    // `afterSave()`'s DVR and request settings
    tabs_input
        .save(
            Owner::Playlist(playlist.id),
            playlist.user_id.unwrap_or(user.id),
            &user,
            now,
        )
        .await?;
    if after.dynamic_groups_config != playlist.dynamic_groups_config {
        crate::media::dynamic_groups::rules_saved(playlist.id).await?;
    }
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

/// The create page (`CreatePlaylist`): the form's steps over an unsaved source.
pub async fn create(user: Authenticated<User>) -> laravel::Result<Response> {
    let playlist = super::sources::new_source(&user).await?;
    let settings = GeneralSettings::load().await?;
    Ok(Edit {
        title: lang::trans("New source", &[]),
        actions: Vec::new(),
        form: form(&playlist, &settings, &user).await?,
    }
    .render()
    .into_response())
}

/// The create wizard's Auth step.
#[laravel::input]
#[validate(anyone)]
pub struct CreateAuth {
    /// The source's name, checked here too so its error comes with the auth's
    name: Option<String>,
    auth_option: Option<String>,
    existing_auth_id: Option<String>,
    auth_name: Option<String>,
    #[validate(UrlSafeCredential, label = "Username")]
    auth_username: Option<String>,
    #[validate(UrlSafeCredential, label = "Password")]
    auth_password: Option<String>,
}

/// Create the source (`CreatePlaylist::create()`), then its `afterCreate()`: the profiles, the
/// picked or new auth, and the `created` hooks (its first import). Back to the list.
pub async fn store(user: Authenticated<User>, request: Request) -> laravel::Result<Redirect> {
    let blank = super::sources::new_source(&user).await?;
    let auth: CreateAuth = request.validate().await?;
    // `required()`: the name, and a new auth's fields (only sent while it's picked)
    let creating_auth = auth.auth_option.as_deref() == Some("create");
    let mut errors = InvalidInput::new();
    for (field, label, value) in [
        ("name", "Name", auth.name.as_ref(), true),
        ("auth_name", "Auth Name", auth.auth_name.as_ref(), creating_auth),
        ("auth_username", "Username", auth.auth_username.as_ref(), creating_auth),
        ("auth_password", "Password", auth.auth_password.as_ref(), creating_auth),
    ]
    .into_iter()
    .filter(|(_, _, _, required)| *required)
    .map(|(field, label, value, _)| (field, label, value))
    {
        if value.is_none_or(|value| value.trim().is_empty()) {
            errors.add(
                field.to_owned(),
                lang::trans(
                    "The :attribute field is required.",
                    &[("attribute", &lang::trans(label, &[]))],
                ),
            );
        }
    }
    if !errors.is_empty() {
        return Err(errors.into());
    }
    let Prepared {
        mut after,
        additional_profiles,
        primary_profile_max_streams,
        ..
    } = prepare(&user, &blank, &request).await?;
    let now = fresh_timestamp().await?;
    after.id = actions::create(&after, now).await?;

    if let Sometimes::Present(items) = additional_profiles {
        save_additional_profiles(&after, items, now).await?;
    }
    let primary_max = match primary_profile_max_streams {
        Sometimes::Present(max) => max,
        Sometimes::Missing => None,
    };
    crate::playlist::profiles::ensure_m3u_primary_profile(&after, primary_max).await?;
    match auth.auth_option.as_deref() {
        // Only an auth no playlist has (`! $auth->isAssigned()`)
        Some("existing") => {
            let (offered, _) = auth_choices(&blank).await?;
            if let Some(id) = auth
                .existing_auth_id
                .filter(|id| offered.iter().any(|choice| &choice.value == id))
                .and_then(|id| id.parse::<i64>().ok())
            {
                actions::assign_auths(after.id, &[], &[id], now).await?;
            }
        }
        Some("create") => {
            let name = auth
                .auth_name
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| format!("Auth for {}", after.name));
            let username = auth.auth_username.unwrap_or_default();
            let password = auth.auth_password.unwrap_or_default();
            let id: i64 = db::table("playlist_auths")
                .insert_get_id(
                    Values::new()
                        .set("user_id", user.id)
                        .set("name", name)
                        .set("username", username)
                        .set("password", password)
                        .set("enabled", true)
                        .set("created_at", now)
                        .set("updated_at", now),
                    "id",
                )
                .await?;
            actions::assign_auths(after.id, &[], &[id], now).await?;
        }
        _ => {}
    }
    actions::created(after.id, now).await?;
    if after.dynamic_groups_config.as_ref().is_some_and(php_json::truthy) {
        crate::media::dynamic_groups::rules_saved(after.id).await?;
    }
    toast("success", "Created", None)?;
    Ok(Redirect::to("/playlists"))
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
    Params(record): Params<String>,
    Valid(input): Valid<ConnectionTest>,
) -> laravel::Result<Redirect> {
    super::sources::find_or_new(&user, &record).await?;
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
    Params(record): Params<String>,
    Valid(input): Valid<ConnectionTest>,
) -> laravel::Result<Redirect> {
    let playlist = super::sources::find_or_new(&user, &record).await?;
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
    let xtream = form_connection(
        url.clone(),
        username,
        password,
        input.user_agent.clone(),
        input.disable_ssl_verification,
    );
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

/// Whether an optional text is empty (Filament's `blank()`).
fn blank(value: &Option<String>) -> bool {
    value.as_deref().is_none_or(|value| value.trim().is_empty())
}

/// One of the Additional Profiles (a `playlist_profiles` row that isn't the primary).
#[laravel::input]
pub struct ProfileItem {
    id: Option<i64>,
    #[validate(max_length(255))]
    name: Option<String>,
    #[validate(max_length(255), UrlIsAllowed, label = "Provider URL")]
    url: Option<String>,
    #[validate(max_length(255), label = "Username")]
    username: Option<String>,
    #[validate(max_length(255), label = "Password")]
    password: Option<String>,
    #[validate(min_value(1), label = "Max Streams")]
    max_streams: Option<i32>,
    priority: Option<i32>,
    enabled: Option<bool>,
}

/// The Additional Profiles repeater's relationship: the source's other profiles updated,
/// added and removed as the list says. M3U profiles take a pasted URL's account; Xtream ones
/// at one stream ask the provider for their limit (`mutateRelationshipDataBefore*Using()`).
async fn save_additional_profiles(playlist: &Playlist, items: Vec<ProfileItem>, now: Timestamp) -> laravel::Result<()> {
    let existing = PlaylistProfile::query()
        .filter(PlaylistProfile::playlist_id.eq(playlist.id) & PlaylistProfile::is_primary.eq(false))
        .get()
        .await?;
    let mut kept = Vec::new();
    for item in items {
        let stored = item.id.and_then(|id| existing.iter().find(|profile| profile.id == id));
        let filled = |value: Option<String>| value.filter(|value| !value.trim().is_empty());
        let mut url = filled(item.url).or_else(|| stored.and_then(|profile| profile.url.clone()));
        let mut username = item.username;
        let mut password = filled(item.password).or_else(|| stored.and_then(|profile| profile.password.clone()));
        let mut max_streams = item.max_streams.unwrap_or(1);
        if playlist.xtream {
            if max_streams <= 1 && !blank(&username) && !blank(&password) {
                let server = url
                    .clone()
                    .or_else(|| {
                        playlist
                            .config("url")
                            .or_else(|| playlist.config("server"))
                            .map(php_json::to_string)
                    })
                    .filter(|server| !server.is_empty());
                if let Some(server) = server {
                    let xtream = form_connection(
                        server,
                        username.clone().unwrap_or_default(),
                        password.clone().unwrap_or_default(),
                        playlist.user_agent.clone(),
                        Some(playlist.disable_ssl_verification),
                    );
                    if let Ok(found) = crate::playlist::profiles::test_credentials(xtream).await?
                        && found.max_connections > 1
                    {
                        max_streams = i32::try_from(found.max_connections).unwrap_or(i32::MAX);
                    }
                }
            }
        } else {
            (url, username, password) = PlaylistProfile::normalize_m3u_input(url, username, password, stored);
        }
        let values = Values::new()
            .set("name", item.name)
            .set("url", url)
            .set("username", username.unwrap_or_default())
            .set("password", password.unwrap_or_default())
            .set("max_streams", max_streams)
            .set("priority", item.priority.unwrap_or(0))
            .set("enabled", item.enabled.unwrap_or(true))
            .set("updated_at", now);
        match stored {
            Some(profile) => {
                db::table("playlist_profiles")
                    .filter(col("id").eq(profile.id))
                    .update(values)
                    .await?;
                kept.push(profile.id);
            }
            None => {
                let id: i64 = db::table("playlist_profiles")
                    .insert_get_id(
                        values
                            .set("playlist_id", playlist.id)
                            .set("user_id", playlist.user_id)
                            .set("is_primary", false)
                            .set("created_at", now),
                        "id",
                    )
                    .await?;
                kept.push(id);
            }
        }
    }
    let removed: Vec<i64> = existing
        .iter()
        .map(|profile| profile.id)
        .filter(|id| !kept.contains(id))
        .collect();
    if !removed.is_empty() {
        db::table("playlist_profiles")
            .filter(col("id").is_in(removed))
            .delete()
            .await?;
    }
    Ok(())
}

/// What a profile test sends: the profile's card (and its place in the list), and the form's
/// request settings.
#[laravel::input]
#[validate(anyone)]
pub struct ProfileTest {
    xtream_url: Option<String>,
    xtream_username: Option<String>,
    xtream_password: Option<String>,
    user_agent: Option<String>,
    disable_ssl_verification: Option<bool>,
    value: Option<ProfileItem>,
    index: Option<usize>,
}

/// "Test Primary": the saved account (else the form's), whose limit the primary profile takes
/// while it's still at one stream.
pub async fn test_primary_profile(
    user: Authenticated<User>,
    Params(record): Params<String>,
    Valid(input): Valid<ProfileTest>,
) -> laravel::Result<Redirect> {
    let playlist = super::sources::find_or_new(&user, &record).await?;
    let saved = |key: &str| {
        playlist
            .config(key)
            .filter(|value| !value.is_null())
            .map(php_json::to_string)
    };
    let (server, username, password) = if playlist.xtream_config.as_ref().is_some_and(php_json::truthy) {
        (
            saved("url").or_else(|| saved("server")).unwrap_or_default(),
            saved("username").unwrap_or_default(),
            saved("password").unwrap_or_default(),
        )
    } else {
        let filled = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
        let (Some(server), Some(username), Some(password)) = (
            filled(&input.xtream_url),
            filled(&input.xtream_username),
            filled(&input.xtream_password),
        ) else {
            toast(
                "error",
                "Missing Credentials",
                Some("Please configure Xtream credentials first."),
            )?;
            return Ok(Redirect::back());
        };
        (server, username, password)
    };
    let xtream = form_connection(
        server,
        username,
        password,
        input.user_agent,
        input.disable_ssl_verification,
    );
    match crate::playlist::profiles::test_credentials(xtream).await? {
        Ok(found) => {
            if let Some(primary) = PlaylistProfile::primary_for(playlist.id).await?
                && primary.max_streams.is_none_or(|max| max <= 1)
                && found.max_connections > 0
            {
                db::table("playlist_profiles")
                    .filter(col("id").eq(primary.id))
                    .update(
                        Values::new()
                            .set("max_streams", found.max_connections)
                            .set("updated_at", fresh_timestamp().await?),
                    )
                    .await?;
            }
            toast("success", "Primary Account Valid ✓", Some(&describe_test(&found)))?;
        }
        Err(error) => toast("error", "Primary Account Test Failed", Some(&error))?,
    }
    Ok(Redirect::back())
}

/// An additional profile's "Test": its account (its saved password when the card's is blank),
/// whose limit fills the card's Max Streams while that's still at one.
pub async fn test_profile(
    user: Authenticated<User>,
    Params(record): Params<String>,
    Valid(input): Valid<ProfileTest>,
) -> laravel::Result<Redirect> {
    let playlist = super::sources::find_or_new(&user, &record).await?;
    let Some(item) = input.value else {
        toast(
            "error",
            "Missing Credentials",
            Some("Please enter username and password first."),
        )?;
        return Ok(Redirect::back());
    };
    let mut password = item.password.clone().filter(|password| !password.is_empty());
    if password.is_none()
        && let Some(profile_id) = item.id
    {
        password = PlaylistProfile::query()
            .filter(PlaylistProfile::id.eq(profile_id) & PlaylistProfile::playlist_id.eq(playlist.id))
            .first()
            .await?
            .and_then(|profile| profile.password);
    }
    let (Some(username), Some(password)) = (item.username.clone().filter(|username| !username.is_empty()), password)
    else {
        toast(
            "error",
            "Missing Credentials",
            Some("Please enter username and password first."),
        )?;
        return Ok(Redirect::back());
    };
    let server = item
        .url
        .clone()
        .filter(|url| !url.is_empty())
        .or_else(|| {
            playlist
                .config("url")
                .or_else(|| playlist.config("server"))
                .map(php_json::to_string)
        })
        .filter(|url| !url.is_empty());
    let Some(server) = server else {
        toast(
            "error",
            "Missing URL",
            Some("Please provide a provider URL or configure the playlist Xtream URL."),
        )?;
        return Ok(Redirect::back());
    };
    let xtream = form_connection(
        server,
        username,
        password,
        input.user_agent,
        input.disable_ssl_verification,
    );
    match crate::playlist::profiles::test_credentials(xtream).await? {
        Ok(found) => {
            if let Some(index) = input.index
                && item.max_streams.is_none_or(|max| max <= 1)
                && found.max_connections > 0
            {
                fill_form(BTreeMap::from([(
                    format!("additional_profiles.{index}.max_streams"),
                    json!(found.max_connections),
                )]))?;
            }
            toast("success", "Profile Valid ✓", Some(&describe_test(&found)))?;
        }
        Err(error) => toast("error", "Profile Test Failed", Some(&error))?,
    }
    Ok(Redirect::back())
}

/// A working account's toast: `Status: .. | Max Connections: .. | Active: ..[ | Expires: ..]`.
fn describe_test(found: &crate::playlist::profiles::CredentialTest) -> String {
    let expires = found
        .exp_date
        .as_ref()
        .map(|date| format!(" | Expires: {date}"))
        .unwrap_or_default();
    format!(
        "Status: {} | Max Connections: {} | Active: {}{expires}",
        found.status, found.max_connections, found.active_cons
    )
}

/// `XtreamService::make(xtream_config: ..)->withRequestSettings(..)`: an account alone (no
/// failover), with the form's user agent and SSL setting.
fn form_connection(
    server: String,
    username: String,
    password: String,
    user_agent: Option<String>,
    disable_ssl_verification: Option<bool>,
) -> Xtream {
    Xtream {
        server,
        username,
        password,
        fallback_urls: Vec::new(),
        user_agent: user_agent
            .filter(|agent| !agent.is_empty())
            .unwrap_or_else(|| xtream_connection::DEFAULT_USER_AGENT.to_owned()),
        verify_tls: !disable_ssl_verification.unwrap_or(false),
        retry_limit: 5,
    }
}
