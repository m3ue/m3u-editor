//! An EPG's create and edit form (`CreateEpg`, `EditEpg`, `EpgResource::getForm()`): its
//! type (a file, URL or path, or SchedulesDirect), the SchedulesDirect account with its
//! connection test and lineup search, the XMLTV source, the provider playlist, scheduling and
//! mapping, and the edit page's SchedulesDirect lineup and delete actions.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::http::UploadedFile;
use laravel::prelude::*;
use laravel::str::Uuid;
use laravel::time::tz::TimeZone;
use laravel::validation::{Rules, Sometimes, invalid};
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use crate::epg::actions;
use crate::epg::schedules_direct::{self, Client, SdError};
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::rules::Cron;
use crate::http::handlers::ui::resource::rules::{UrlOrLocalPath, url_or_upload};
use crate::http::handlers::ui::resource::{
    Action, Choice, Field, FieldAction, Form, FormSection, FormTab, Icon, Method, Tone, toast,
};
use crate::models::{Epg, Playlist, User};
use crate::support::cron::{self, NextRun};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, php_date_format};
use laravel::lang;

/// The XMLTV fetch's default user agent (`TextInput::make('user_agent')->default()`).
const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/115.0.0.0 Safari/537.36";

/// SchedulesDirect's countries when they can't be fetched (or SchedulesDirect is off).
const FALLBACK_COUNTRIES: [(&str, &str); 2] = [("USA", "United States"), ("CAN", "Canada")];

/// An EPG's form page.
#[derive(Page)]
#[page("epgs/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

/// The user's EPGs, less the merged ones (`getEloquentQuery()`).
async fn find(user: &User, id: i64) -> laravel::Result<Epg> {
    Epg::query()
        .filter(Epg::user_id.eq(user.id) & Epg::is_merged.eq(false))
        .find(id)
        .await?
        .or_abort(404)
}

/// The EPG a field route serves: the one being edited, or an unsaved one for `create`.
async fn find_or_new(user: &User, record: &str) -> laravel::Result<Epg> {
    if record == "create" {
        return Ok(new_epg(user));
    }
    let id = record.parse().ok().or_abort(404)?;
    find(user, id).await
}

/// An EPG's record path, `/epgs/create` while it's still unsaved.
fn record_path(epg: &Epg) -> String {
    if epg.id == 0 {
        "/epgs/create".to_owned()
    } else {
        format!("/epgs/{}", epg.id)
    }
}

/// An unsaved EPG with the create form's defaults over the table's own.
pub(in crate::http::handlers::ui::epg) fn new_epg(user: &User) -> Epg {
    let uuid = crate::support::strings::ordered_uuid(app_time::instant());
    Epg {
        id: 0,
        uuid: Uuid::parse_str(&uuid).unwrap_or_default(),
        user_id: user.id,
        name: String::new(),
        url: None,
        channel_count: 0,
        is_cached: Some(false),
        is_merged: Some(false),
        programme_count: 0,
        cache_meta: None,
        cache_progress: 100.0,
        status: "pending".to_owned(),
        processing: false,
        progress: 100.0,
        sd_progress: 0.0,
        resync_attempt: 0,
        auto_resync_on_failure: false,
        auto_resync_retries: 3,
        synced: None,
        sync_time: None,
        errors: None,
        source_type: Some("url".to_owned()),
        sd_username: None,
        sd_password: None,
        sd_country: Some("USA".to_owned()),
        sd_postal_code: None,
        sd_token: None,
        sd_token_expires_at: None,
        sd_login_cooldown_until: None,
        sd_cooldown_reason: None,
        sd_auth_blocked_code: None,
        sd_auth_blocked_message: None,
        sd_backoff_attempts: 0,
        sd_lineup_ids: None,
        sd_days_to_import: 3,
        sd_metadata: None,
        sd_debug: false,
        sd_errors: None,
        uploads: None,
        auto_sync: true,
        user_agent: Some(DEFAULT_USER_AGENT.to_owned()),
        disable_ssl_verification: false,
        sync_interval: None,
        cache_time: None,
        playlist_id: None,
        preferred_local: None,
        created_at: None,
        updated_at: None,
        channels: Default::default(),
        __connection: Default::default(),
    }
}

fn is_schedules_direct(epg: &Epg) -> bool {
    epg.source_type.as_deref() == Some("schedules_direct")
}

/// The edit page, with its SchedulesDirect actions and delete.
pub async fn edit(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Response> {
    let epg = find(&user, id).await?;
    let settings = GeneralSettings::load().await?;
    Ok(Edit {
        title: epg.name.clone(),
        actions: header_actions(&epg),
        form: form(&epg, &user, &settings).await?,
    }
    .render()
    .into_response())
}

/// The create page (`CreateEpg`).
pub async fn create(user: Authenticated<User>) -> laravel::Result<Response> {
    let epg = new_epg(&user);
    let settings = GeneralSettings::load().await?;
    Ok(Edit {
        title: lang::get!("New EPG"),
        actions: Vec::new(),
        form: form(&epg, &user, &settings).await?,
    }
    .render()
    .into_response())
}

/// `EditEpg::getHeaderActions()`: View, then Retry SchedulesDirect Login, Manage SD Lineups
/// and Delete (which, for an EPG with lineups, offers to take them off the account too).
fn header_actions(epg: &Epg) -> Vec<Action> {
    let mut actions = vec![Action::visit("view", "View EPG", record_path(epg)).icon(Icon::Eye)];
    actions.extend(sd_actions(epg));
    actions.push(delete_action(epg));
    actions
}

/// Retry SchedulesDirect Login and Manage SD Lineups, which the view page shows too.
pub(super) fn sd_actions(epg: &Epg) -> Vec<Action> {
    let path = record_path(epg);
    let schedules_direct = is_schedules_direct(epg) && !epg.is_schedules_direct_disabled();
    let mut actions = Vec::new();
    if schedules_direct && epg.sd_auth_blocked_code.is_some() {
        actions.push(
            Action::post(
                "retry_sd_login",
                "Retry SchedulesDirect Login",
                format!("{path}/retry-sd-login"),
            )
            .icon(Icon::KeyRound)
            .confirm(
                "Retry SchedulesDirect Login",
                epg.sd_auth_blocked_message.as_deref(),
                "Yes, retry login",
            ),
        );
    }
    if schedules_direct {
        actions.push(
            Action::post(
                "manage_sd_lineups",
                "Manage SD Lineups",
                format!("{path}/manage-sd-lineups"),
            )
            .icon(Icon::List)
            .confirm(
                "Manage SchedulesDirect Lineups",
                Some("View and remove lineups from your SchedulesDirect account."),
                "Remove Selected Lineup",
            )
            .field(
                Field::select("lineup_to_remove", "Lineup to Remove", Vec::new())
                    .options_from(format!("{path}/sd-account-lineups"), &[])
                    .help("Select the lineup you want to remove from your SchedulesDirect account."),
            )
            .rules_from::<RemoveLineup>(),
        );
    }
    actions
}

/// Delete (which, for an EPG with lineups, offers to take them off the account too).
fn delete_action(epg: &Epg) -> Action {
    let path = record_path(epg);
    let mut delete = Action::delete("delete", "Delete", format!("{path}?to=index"));
    if is_schedules_direct(epg) && !epg.lineup_ids().is_empty() {
        delete = delete
            .confirm(
                "Delete",
                Some(
                    "Delete this EPG? You can optionally also remove its lineups from your SchedulesDirect account to free up lineup slots. Lineups used by another EPG are kept.",
                ),
                "Delete",
            )
            .field(
                Field::toggle("delete_sd_lineup", "Also delete lineups from SchedulesDirect account")
                    .on()
                    .help("Removing unused lineups from your SchedulesDirect account frees up slots for new ones."),
            );
    } else {
        delete = delete.confirm("Delete", Some("Are you sure you would like to do this?"), "Delete");
    }
    delete
}

/// The form, filled with the EPG's values.
async fn form(epg: &Epg, user: &User, settings: &GeneralSettings) -> laravel::Result<Form> {
    let creating = epg.id == 0;
    let path = record_path(epg);
    let sd_enabled = crate::config::schedules_direct_enabled();
    let timezone = settings.timezone();
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());

    // `source_type` is `hiddenOn('edit')`
    let mut general = vec![Field::text("name", "Name").help("Enter the name of the EPG. Internal use only.")];
    if creating {
        let mut types = vec![Choice::new("url", "File, URL or Path").icon(Icon::Link)];
        if sd_enabled {
            types.push(Choice::new("schedules_direct", "SchedulesDirect").icon(Icon::Zap));
        }
        general.push(
            Field::buttons("source_type", "EPG type", types)
                .default("url")
                .help("Choose between URL/file upload or SchedulesDirect integration"),
        );
    }

    let mut schedules_direct = Vec::new();
    if epg.sd_auth_blocked_code.is_some() {
        schedules_direct.push(
            Field::callout(
                "sd_auth_blocked",
                Some("SchedulesDirect login rejected"),
                epg.sd_auth_blocked_message.clone().unwrap_or_default(),
                Tone::Danger,
            )
            .column_span_full(),
        );
    }
    schedules_direct.extend([
        Field::text("sd_username", "Username")
            .link("SchedulesDirect", "https://www.schedulesdirect.org/"),
        Field::password("sd_password", "Password"),
        Field::select("sd_country", "Country", Vec::new())
            .default("USA")
            .options_from(format!("{path}/sd-countries"), &[]),
        Field::text("sd_postal_code", "Postal Code"),
        Field::search_select(
            "sd_lineup_ids",
            "Lineups",
            format!("{path}/sd-lineups"),
            &["sd_country", "sd_postal_code", "sd_username", "sd_password"],
            lineup_labels(epg).await,
        )
        .search_by_post()
        .help("Select one or more SchedulesDirect lineups. Lineups not yet on your SchedulesDirect account are added on the next sync."),
        Field::number("sd_days_to_import", "Days to Import", Some(1), Some(14))
            .default("3")
            .help("Number of days to import from SchedulesDirect (1-14)"),
        Field::toggle("sd_metadata_enabled", "Import  Metadata").help(
            "Enable to import additional program images (NOTE: this can significantly increase import time)",
        ),
    ]);
    if !creating {
        schedules_direct.push(
            Field::toggle("sd_debug", "Enable Debugging")
                .help("This should be disabled unless directed by SchedulesDirect support"),
        );
    }
    if sd_enabled {
        schedules_direct.push(
            Field::buttons_row(
                "sd_actions",
                vec![
                    FieldAction::new("test_connection", "Test Connection", format!("{path}/test-sd"))
                        .icon(Icon::Wifi)
                        .sends(&["sd_username", "sd_password"]),
                    FieldAction::new("browse_lineups", "View Lineups", format!("{path}/browse-sd-lineups"))
                        .icon(Icon::Tv)
                        .sends(&["sd_country", "sd_postal_code", "sd_username", "sd_password"]),
                ],
            )
            .column_span_full(),
        );
    }

    let mut xmltv = vec![
        Field::text("url", "URL or Local file path")
            .column_span_full()
            .link("XMLTV Format", "https://github.com/XMLTV/xmltv/blob/master/xmltv.dtd")
            .help("Enter the URL of the XMLTV guide data. If this is a local file, you can enter a full or relative path. If changing URL, the guide data will be re-imported. Use with caution as this could lead to data loss if the new guide differs from the old one."),
        Field::file("uploads", "File", &[])
            .large_upload()
            .column_span_full()
            .help("Upload the XMLTV file for the EPG. This will be used to import the guide data."),
    ];
    // Filament's upload field shows the stored file; this one can't, so it's named beside it
    if let Some(upload) = epg.upload_path() {
        let name = upload.rsplit('/').next().unwrap_or(&upload).to_owned();
        xmltv.push(Field::display("current_upload", "Current file", name).column_span_full());
    }
    xmltv.extend([
        Field::text("user_agent", "User Agent")
            .column_span(2)
            .help("User agent string to use for fetching the EPG."),
        Field::toggle("disable_ssl_verification", "Disable SSL verification")
            .help("Only disable this if you are having issues."),
    ]);

    let playlists: Vec<(String, String)> = Playlist::query()
        .filter(Playlist::user_id.eq(user.id))
        .order_by(Playlist::name.asc())
        .get()
        .await?
        .into_iter()
        .map(|playlist| (playlist.id.to_string(), playlist.name))
        .collect();
    let mut provider = vec![
        Field::select("playlist_id", "Provider Playlist", playlists)
            .help("Tie this EPG to a playlist from the same provider so the playlist's DNS failover keeps this EPG's URL in sync (optional)."),
    ];
    if provider_hosts_mismatch(epg.url.as_deref(), epg.playlist_id).await? {
        provider.push(
            Field::callout(
                "provider_mismatch",
                None,
                lang::get!("This EPG's source does not appear to match the selected playlist's provider. The link still works, but DNS sync and optimized import are designed for same-provider pairs."),
                Tone::Warning,
            )
            .column_span_full(),
        );
    }

    // `helperText(fn (Get $get))`: the saved schedule's next run, and SchedulesDirect's limit
    let next_sync = match cron::next_run(epg.sync_interval.as_deref().unwrap_or_default(), &timezone) {
        NextRun::At(at) => lang::get!(
            "Next scheduled sync: :date",
            date = php_date_format::format(&at, &date_format)
        ),
        _ => r#"Specify the CRON schedule for automatic sync, e.g. "0 */6 * * *"."#.to_owned(),
    };
    let sd_limit = lang::get!("Schedules Direct will sync, at most, once per hour, regardless of configured schedule.");
    // `DateFormatService::format()`: the column holds the editor's wall clock, read as UTC
    let last_synced = epg.synced.map_or_else(
        || lang::get!("Never"),
        |at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format),
    );
    let sd_help = format!("{next_sync} {sd_limit}");
    let sync_schedule = Field::cron("sync_interval", "Sync Schedule")
        .visible_when("auto_sync")
        .suffix(settings.timezone_name())
        .placeholder("0 */6 * * *");
    let sync_schedule = match (creating, is_schedules_direct(epg)) {
        (true, _) => sync_schedule
            .help(&next_sync)
            .help_when_all(&[("source_type", json!("schedules_direct"))], &sd_help),
        (false, true) => sync_schedule.help(&sd_help),
        (false, false) => sync_schedule.help(&next_sync),
    };
    let scheduling = vec![
        Field::toggle("auto_sync", "Automatically sync EPG")
            .on()
            .help("When enabled, the EPG will be automatically re-synced at the specified interval."),
        sync_schedule,
        Field::toggle("auto_resync_on_failure", "Auto resync on failure")
            .visible_when("auto_sync")
            .help("When enabled, automatically re-syncs if the EPG fails or returns 0 channels after sync."),
        Field::number("auto_resync_retries", "Max retry attempts", Some(1), Some(10))
            .default("3")
            .visible_when("auto_sync")
            .visible_when("auto_resync_on_failure")
            .help("Number of retry attempts before giving up. Each retry waits attempt × 60 seconds (1 min, 2 min, 3 min…)."),
        Field::display("last_synced", "Last Synced", last_synced).column_span_full(),
    ];

    // The type is picked only while creating (`hiddenOn('edit')`), so an edit page draws its
    // type's sections; a field's conditions can only follow fields the form draws
    let saved_type = epg.source_type.as_deref().unwrap_or("url");
    let for_type = |section: FormSection, source_type: &str| {
        if creating {
            Some(section.visible_when_equals("source_type", source_type))
        } else {
            (saved_type == source_type).then_some(section)
        }
    };
    let sections: Vec<FormSection> = [
        Some(FormSection::new(None, general).columns(2)),
        for_type(
            FormSection::new(Some("SchedulesDirect Configuration"), schedules_direct)
                .description("Configure your SchedulesDirect account settings")
                .columns(2),
            "schedules_direct",
        ),
        for_type(
            FormSection::new(Some("XMLTV File, URL or Path"), xmltv)
                .description("You can either upload an XMLTV file or provide a URL to an XMLTV file. File should conform to the XMLTV format.")
                .columns(3),
            "url",
        ),
        for_type(
            FormSection::new(Some("Provider"), provider)
                .description("Optionally tie this EPG to a playlist from the same provider."),
            "url",
        ),
        Some(
            FormSection::new(Some("Scheduling"), scheduling)
                .description("Auto sync and scheduling options")
                .columns(2),
        ),
        Some(FormSection::new(
            Some("Mapping"),
            vec![
                Field::text("preferred_local", "Preferred Locale")
                    .placeholder("en")
                    .help("Enter your desired locale - if you're not sure what to put here, look at your EPG source. If you see entries like \"CHANNEL.en\", then \"en\" would be a good choice if you prefer English. This is used when mapping the EPG to a playlist. If the EPG has multiple locales, this will be used as the preferred locale when a direct match is not found."),
            ],
        )
        .description("Settings used when mapping EPG to a Playlist.")),
    ]
    .into_iter()
    .flatten()
    .collect();

    let metadata_enabled = epg
        .sd_metadata
        .as_ref()
        .and_then(|metadata| metadata.get("enabled"))
        .is_some_and(crate::support::json::truthy);
    let values = BTreeMap::from([
        ("name".to_owned(), json!(epg.name)),
        (
            "source_type".to_owned(),
            json!(epg.source_type.as_deref().unwrap_or("url")),
        ),
        ("sd_username".to_owned(), json!(epg.sd_username)),
        ("sd_password".to_owned(), json!(epg.sd_password)),
        ("sd_country".to_owned(), json!(epg.sd_country)),
        ("sd_postal_code".to_owned(), json!(epg.sd_postal_code)),
        ("sd_lineup_ids".to_owned(), json!(epg.lineup_ids())),
        ("sd_days_to_import".to_owned(), json!(epg.sd_days_to_import)),
        ("sd_metadata_enabled".to_owned(), json!(metadata_enabled)),
        ("sd_debug".to_owned(), json!(epg.sd_debug)),
        ("url".to_owned(), json!(epg.url)),
        ("user_agent".to_owned(), json!(epg.user_agent)),
        (
            "disable_ssl_verification".to_owned(),
            json!(epg.disable_ssl_verification),
        ),
        (
            "playlist_id".to_owned(),
            json!(epg.playlist_id.map(|id| id.to_string())),
        ),
        ("auto_sync".to_owned(), json!(epg.auto_sync)),
        ("sync_interval".to_owned(), json!(epg.sync_interval)),
        ("auto_resync_on_failure".to_owned(), json!(epg.auto_resync_on_failure)),
        ("auto_resync_retries".to_owned(), json!(epg.auto_resync_retries)),
        ("preferred_local".to_owned(), json!(epg.preferred_local)),
    ]);
    Ok(Form {
        url: if creating { "/epgs".to_owned() } else { path },
        method: if creating { Method::Post } else { Method::Put },
        tabs: vec![FormTab::new("general", "General", sections)],
        values,
        submit_label: if creating { "Create" } else { "Save changes" }.to_owned(),
    }
    .rules_from::<EpgForm>())
}

/// The saved lineups' labels (`getOptionLabelsUsing()`): "Name - ID (transport)" from the
/// postal code's headends, else the IDs.
async fn lineup_labels(epg: &Epg) -> BTreeMap<String, String> {
    let ids = epg.lineup_ids();
    let mut labels: BTreeMap<String, String> = ids.iter().map(|id| (id.clone(), id.clone())).collect();
    if ids.is_empty() || !crate::config::schedules_direct_enabled() || !is_schedules_direct(epg) {
        return labels;
    }
    let (Some(country), Some(postal_code)) = (filled(&epg.sd_country), filled(&epg.sd_postal_code)) else {
        return labels;
    };
    if !epg.has_schedules_direct_credentials() {
        return labels;
    }
    if let Ok(found) = headend_lineups(form_client(epg.clone()).await, &country, &postal_code).await {
        for (id, label) in found {
            if let Some(existing) = labels.get_mut(&id) {
                *existing = label;
            }
        }
    }
    labels
}

/// A client for the form's (unsaved) credentials, which records nothing on the account.
async fn form_client(mut epg: Epg) -> Client {
    let timezone = GeneralSettings::load()
        .await
        .map(|settings| settings.timezone())
        .unwrap_or(TimeZone::UTC);
    // A form login sends no debug route and stores no token
    epg.sd_debug = false;
    epg.sd_token = None;
    epg.sd_token_expires_at = None;
    Client::new(epg, timezone)
}

/// The postal code's headends' lineups, as "Name - ID (transport)" by ID.
async fn headend_lineups(
    mut client: Client,
    country: &str,
    postal_code: &str,
) -> Result<Vec<(String, String)>, SdError> {
    client.login().await?;
    let mut lineups = Vec::new();
    for headend in client.headends(country, postal_code).await? {
        let transport = text(headend.get("transport"));
        for lineup in headend.get("lineups").and_then(Value::as_array).into_iter().flatten() {
            let id = text(lineup.get("lineup"));
            let name = text(lineup.get("name"));
            lineups.push((id.clone(), format!("{name} - {id} ({transport})")));
        }
    }
    Ok(lineups)
}

fn text(value: Option<&Value>) -> String {
    value.map(crate::support::json::to_string).unwrap_or_default()
}

fn filled(value: &Option<String>) -> Option<String> {
    value.clone().filter(|value| !value.is_empty() && value != "0")
}

/// `EpgResource::providerHostsMismatch()`: a provider playlist picked whose Xtream hosts don't
/// include the EPG URL's host (a non-Xtream playlist never matches).
async fn provider_hosts_mismatch(url: Option<&str>, playlist_id: Option<i64>) -> laravel::Result<bool> {
    let (Some(url), Some(playlist_id)) = (url.filter(|url| !url.is_empty()), playlist_id) else {
        return Ok(false);
    };
    let Some(host) = crate::support::url::host(url) else {
        return Ok(false);
    };
    let Some(playlist) = Playlist::query().find(playlist_id).await? else {
        return Ok(false);
    };
    let hosts: Vec<String> = playlist
        .ordered_xtream_urls()
        .iter()
        .filter_map(|url| crate::support::url::host(url))
        .collect();
    Ok(hosts.is_empty() || !hosts.contains(&host))
}

/// The form's fields, each sent only while it's drawn and visible.
#[laravel::input]
#[validate(anyone, rules = Self::rules)]
pub struct EpgForm {
    #[validate(required, max_length(255), label = "Name")]
    name: Sometimes<String>,
    #[validate(one_of(["url", "schedules_direct"]), label = "EPG type")]
    source_type: Sometimes<String>,
    #[validate(required, label = "Username")]
    sd_username: Sometimes<String>,
    #[validate(required, label = "Password")]
    sd_password: Sometimes<String>,
    #[validate(required, max_length(3), label = "Country")]
    sd_country: Sometimes<String>,
    #[validate(required, label = "Postal Code")]
    sd_postal_code: Sometimes<String>,
    sd_lineup_ids: Sometimes<Vec<String>>,
    #[validate(required, min_value(1), max_value(14), label = "Days to Import")]
    sd_days_to_import: Sometimes<i64>,
    sd_metadata_enabled: Sometimes<bool>,
    sd_debug: Sometimes<bool>,
    #[validate(max_length(255), UrlOrLocalPath, label = "URL or Local file path")]
    url: Sometimes<Option<String>>,
    #[validate(file, label = "File")]
    uploads: Option<UploadedFile>,
    #[validate(required, label = "User Agent")]
    user_agent: Sometimes<String>,
    disable_ssl_verification: Sometimes<bool>,
    playlist_id: Sometimes<Option<String>>,
    auto_sync: Sometimes<bool>,
    #[validate(Cron, label = "Sync Schedule")]
    sync_interval: Sometimes<Option<String>>,
    auto_resync_on_failure: Sometimes<bool>,
    #[validate(min_value(1), max_value(10), label = "Max retry attempts")]
    auto_resync_retries: Sometimes<i16>,
    #[validate(max_length(10), label = "Preferred Locale")]
    preferred_local: Sometimes<Option<String>>,
}

impl EpgForm {
    /// A file, URL or path EPG needs a URL without a file (`requiredWithout('uploads')`), unless
    /// it already has an uploaded file.
    async fn rules(&self, request: &Request, rules: Rules) -> laravel::Result<Rules> {
        let stored = match request.route_as::<i64>("record") {
            Ok(id) => Epg::find(id).await?,
            Err(_) => None,
        };
        let source_type = match &self.source_type {
            Sometimes::Present(source_type) => Some(source_type.as_str()),
            Sometimes::Missing => stored.as_ref().and_then(|epg| epg.source_type.as_deref()),
        };
        let url_type = source_type.unwrap_or("url") == "url";
        if !url_type || stored.and_then(|epg| epg.upload_path()).is_some() {
            return Ok(rules);
        }
        Ok(url_or_upload(rules))
    }
}

/// The form's values onto a copy of the EPG, once every check passes: nothing is saved yet.
async fn prepare(user: &User, epg: &Epg, request: &Request) -> laravel::Result<Epg> {
    let input: EpgForm = request.validate().await?;
    let mut after = epg.clone();
    // The type is picked only while creating
    if epg.id == 0
        && let Sometimes::Present(source_type) = input.source_type
    {
        laravel::abort_if(
            source_type == "schedules_direct" && !crate::config::schedules_direct_enabled(),
            422,
        )?;
        after.source_type = Some(source_type);
    }
    if let Sometimes::Present(name) = input.name {
        after.name = name;
    }
    if let Sometimes::Present(username) = input.sd_username {
        after.sd_username = Some(username);
    }
    if let Sometimes::Present(password) = input.sd_password {
        after.sd_password = Some(password);
    }
    if let Sometimes::Present(country) = input.sd_country {
        after.sd_country = Some(country);
    }
    if let Sometimes::Present(postal_code) = input.sd_postal_code {
        after.sd_postal_code = Some(postal_code);
    }
    if let Sometimes::Present(lineups) = input.sd_lineup_ids {
        after.sd_lineup_ids = Some(json!(lineups));
    }
    if let Sometimes::Present(days) = input.sd_days_to_import {
        after.sd_days_to_import = days;
    }
    // `sd_metadata.enabled`, keeping the array's other keys
    if let Sometimes::Present(enabled) = input.sd_metadata_enabled {
        let mut metadata = after
            .sd_metadata
            .clone()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        metadata["enabled"] = json!(enabled);
        after.sd_metadata = Some(metadata);
    }
    if let Sometimes::Present(debug) = input.sd_debug {
        after.sd_debug = debug;
    }
    if let Sometimes::Present(url) = input.url {
        let url = url.filter(|url| !url.is_empty());
        // `CheckIfUrlOrLocalPath(urlOnly: ! isAdmin())`: a path reads a file on the server
        if !user.is_admin && url.as_deref().is_some_and(|url| !url.starts_with("http")) {
            invalid!(url => lang::get!("Must be a valid URL"));
        }
        after.url = url;
    }
    if let Some(file) = input.uploads {
        // `FileUpload::make('uploads')->disk('local')->directory('epg')`, its path cast to JSON
        let path = file.store("epg").disk("local").await?;
        after.uploads = Some(json!(path).to_string());
    }
    if let Sometimes::Present(agent) = input.user_agent {
        after.user_agent = Some(agent);
    }
    if let Sometimes::Present(disabled) = input.disable_ssl_verification {
        after.disable_ssl_verification = disabled;
    }
    // Only one of the user's own playlists (the select offered no others)
    if let Sometimes::Present(playlist_id) = input.playlist_id {
        after.playlist_id = match playlist_id.and_then(|id| id.parse::<i64>().ok()) {
            Some(id) => {
                let owned = Playlist::query()
                    .filter(Playlist::id.eq(id) & Playlist::user_id.eq(user.id))
                    .exists()
                    .await?;
                if !owned {
                    invalid!(playlist_id => lang::get!("The selected :attribute is invalid.", attribute = lang::get!("Provider Playlist")));
                }
                Some(id)
            }
            None => None,
        };
    }
    if let Sometimes::Present(auto_sync) = input.auto_sync {
        after.auto_sync = auto_sync;
    }
    if let Sometimes::Present(interval) = input.sync_interval {
        after.sync_interval = interval.filter(|interval| !interval.is_empty());
    }
    if let Sometimes::Present(resync) = input.auto_resync_on_failure {
        after.auto_resync_on_failure = resync;
    }
    if let Sometimes::Present(retries) = input.auto_resync_retries {
        after.auto_resync_retries = retries;
    }
    if let Sometimes::Present(locale) = input.preferred_local {
        after.preferred_local = locale.filter(|locale| !locale.is_empty());
    }
    Ok(after)
}

/// Save the form.
pub async fn update(user: Authenticated<User>, Params(id): Params<i64>, request: Request) -> laravel::Result<Redirect> {
    let epg = find(&user, id).await?;
    let after = prepare(&user, &epg, &request).await?;
    actions::update(&epg, &after, fresh_timestamp().await?).await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

/// Create the EPG (`CreateEpg::create()`), then its `created` hooks (its first import). On to
/// its edit page, as Filament's create page redirects.
pub async fn store(user: Authenticated<User>, request: Request) -> laravel::Result<Redirect> {
    let blank = new_epg(&user);
    let after = prepare(&user, &blank, &request).await?;
    if after.name.trim().is_empty() {
        invalid!(name => lang::get!("The :attribute field is required.", attribute = lang::get!("Name")));
    }
    let id = actions::create(&after, fresh_timestamp().await?).await?;
    actions::created(id).await?;
    toast("success", "Created", None)?;
    Ok(Redirect::to(format!("/epgs/{id}/edit")))
}

/// What the SchedulesDirect buttons and lineup search send: the form's account and location.
#[laravel::input]
#[validate(anyone)]
pub struct SdAccount {
    sd_username: Option<Value>,
    sd_password: Option<Value>,
    sd_country: Option<Value>,
    sd_postal_code: Option<Value>,
    search: Option<String>,
}

impl SdAccount {
    /// A sent field's value: a search select sends each as a list.
    fn value(value: &Option<Value>) -> Option<String> {
        let value = match value.as_ref()? {
            Value::Array(items) => items.first()?.clone(),
            value => value.clone(),
        };
        Some(crate::support::json::to_string(&value)).filter(|value| !value.is_empty())
    }

    /// The EPG with the form's credentials over its saved ones.
    fn apply(&self, mut epg: Epg) -> Epg {
        epg.sd_username = Self::value(&self.sd_username);
        epg.sd_password = Self::value(&self.sd_password);
        epg
    }
}

/// "Test Connection": a login with the form's credentials, and when its token expires.
pub async fn test_sd(
    user: Authenticated<User>,
    Params(record): Params<String>,
    Valid(input): Valid<SdAccount>,
) -> laravel::Result<Redirect> {
    let epg = find_or_new(&user, &record).await?;
    laravel::abort_if(!crate::config::schedules_direct_enabled(), 403)?;
    let epg = input.apply(epg);
    if !epg.has_schedules_direct_credentials() {
        toast(
            "error",
            "Missing credentials",
            Some(&lang::get!("Please enter username and password first")),
        )?;
        return Ok(Redirect::back());
    }
    match form_client(epg).await.login().await {
        Ok(token) => {
            // `date('Y-m-d H:i:s', $expires)`, in the editor's timezone
            let timezone = GeneralSettings::load().await?.timezone();
            let expires = php_date_format::format(&token.expires.to_zoned_datetime(timezone), "Y-m-d H:i:s");
            toast(
                "success",
                "Connection successful!",
                Some(&format!("Token expires: {expires}")),
            )?;
        }
        Err(error) => toast("error", "Connection failed", Some(&error.to_string()))?,
    }
    Ok(Redirect::back())
}

/// "View Lineups": the postal code's lineups, in a toast kept until it's closed.
pub async fn browse_sd_lineups(
    user: Authenticated<User>,
    Params(record): Params<String>,
    Valid(input): Valid<SdAccount>,
) -> laravel::Result<Redirect> {
    let epg = find_or_new(&user, &record).await?;
    laravel::abort_if(!crate::config::schedules_direct_enabled(), 403)?;
    let epg = input.apply(epg);
    let (Some(country), Some(postal_code)) = (
        SdAccount::value(&input.sd_country),
        SdAccount::value(&input.sd_postal_code),
    ) else {
        missing_information()?;
        return Ok(Redirect::back());
    };
    if !epg.has_schedules_direct_credentials() {
        missing_information()?;
        return Ok(Redirect::back());
    }
    let mut client = form_client(epg).await;
    let headends = match client.login().await {
        Ok(_) => client.headends(&country, &postal_code).await,
        Err(error) => Err(error),
    };
    match headends {
        Ok(headends) => {
            let mut count = 0;
            let mut list = String::new();
            for headend in &headends {
                let transport = text(headend.get("transport"));
                for lineup in headend.get("lineups").and_then(Value::as_array).into_iter().flatten() {
                    count += 1;
                    list.push_str(&format!("{} ({transport}) • \n", text(lineup.get("name"))));
                }
            }
            if list.is_empty() {
                list = "No lineups found for your location".to_owned();
            }
            crate::http::handlers::ui::resource::persistent_toast(
                "success",
                &format!("Found {count} available lineups"),
                Some(&list),
            )?;
        }
        Err(error) => toast("error", "Failed to fetch lineups", Some(&error.to_string()))?,
    }
    Ok(Redirect::back())
}

fn missing_information() -> laravel::Result<()> {
    toast(
        "warning",
        "Missing information",
        Some(&lang::get!("Please fill in all required fields first")),
    )
}

/// The Country select's options (`getCountries()`), the basic list when SchedulesDirect is off
/// or can't be reached. The saved country stays selectable.
pub async fn sd_countries(
    user: Authenticated<User>,
    Params(record): Params<String>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let epg = find_or_new(&user, &record).await?;
    let fallback = || {
        FALLBACK_COUNTRIES
            .iter()
            .map(|(value, label)| Choice::new(value, label))
            .collect::<Vec<_>>()
    };
    if !crate::config::schedules_direct_enabled() {
        let mut choices = fallback();
        if let Some(saved) = filled(&epg.sd_country)
            && !choices.iter().any(|choice| choice.value == saved)
        {
            choices.push(Choice::new(&saved, &saved));
        }
        return Ok(Json(choices));
    }
    let Ok(countries) = schedules_direct::account::countries().await else {
        return Ok(Json(fallback()));
    };
    let mut choices = Vec::new();
    for region in countries.as_object().into_iter().flat_map(|regions| regions.values()) {
        for country in region.as_array().into_iter().flatten() {
            choices.push(Choice::new(
                &text(country.get("shortName")),
                &text(country.get("fullName")),
            ));
        }
    }
    Ok(Json(choices))
}

/// The Lineups search (`getSearchResultsUsing()`): the postal code's lineups whose name holds
/// the search, with the form's credentials. Nothing without them.
pub async fn sd_lineup_search(
    user: Authenticated<User>,
    Params(record): Params<String>,
    Valid(input): Valid<SdAccount>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let epg = find_or_new(&user, &record).await?;
    if !crate::config::schedules_direct_enabled() {
        return Ok(Json(Vec::new()));
    }
    let epg = input.apply(epg);
    let (Some(country), Some(postal_code)) = (
        SdAccount::value(&input.sd_country),
        SdAccount::value(&input.sd_postal_code),
    ) else {
        return Ok(Json(Vec::new()));
    };
    if !epg.has_schedules_direct_credentials() {
        return Ok(Json(Vec::new()));
    }
    let search = input.search.unwrap_or_default().to_lowercase();
    let Ok(lineups) = headend_lineups(form_client(epg).await, &country, &postal_code).await else {
        return Ok(Json(Vec::new()));
    };
    // `stripos($lineup['name'], $search)`, the first of a lineup offered by several headends
    let mut choices: Vec<Choice> = Vec::new();
    for (id, label) in lineups {
        let name = label
            .rsplit_once(&format!(" - {id} ("))
            .map_or(label.as_str(), |(name, _)| name);
        if name.to_lowercase().contains(&search) && !choices.iter().any(|choice| choice.value == id) {
            choices.push(Choice::new(&id, &label));
        }
    }
    Ok(Json(choices))
}

/// "Manage SD Lineups"' options: the account's lineups.
pub async fn sd_account_lineups(
    user: Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let epg = find(&user, id).await?;
    if !is_schedules_direct(&epg) || epg.is_schedules_direct_disabled() {
        return Ok(Json(Vec::new()));
    }
    let timezone = GeneralSettings::load().await?.timezone();
    let options = Client::new(epg, timezone)
        .account_lineup_options()
        .await
        .unwrap_or_default();
    Ok(Json(
        options
            .into_iter()
            .map(|(value, label)| Choice::new(&value, &label))
            .collect(),
    ))
}

#[laravel::input]
#[validate(anyone)]
pub struct RemoveLineup {
    #[validate(required, label = "Lineup to Remove")]
    lineup_to_remove: String,
}

/// "Manage SD Lineups": the picked lineup taken off the account.
pub async fn manage_sd_lineups(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<RemoveLineup>,
) -> laravel::Result<Redirect> {
    let epg = find(&user, id).await?;
    laravel::abort_if(!is_schedules_direct(&epg) || epg.is_schedules_direct_disabled(), 403)?;
    let timezone = GeneralSettings::load().await?.timezone();
    let lineup_id = input.lineup_to_remove;
    match Client::new(epg, timezone).remove_lineup(&lineup_id).await {
        Ok(()) => toast(
            "success",
            "Lineup removed",
            Some(&format!(
                "Lineup {lineup_id} has been removed from your SchedulesDirect account."
            )),
        )?,
        Err(error) => toast("error", "Failed to remove lineup", Some(&error.to_string()))?,
    }
    Ok(Redirect::back())
}

/// The delete action's toggle (`getSdDeleteAction()`): its lineups taken off the account first.
/// A failure is logged and the EPG still goes.
pub async fn remove_lineups_before_delete(epg: &Epg) -> laravel::Result<()> {
    if !is_schedules_direct(epg) || epg.lineup_ids().is_empty() {
        return Ok(());
    }
    let timezone = GeneralSettings::load().await?.timezone();
    if let Err(error) = Client::new(epg.clone(), timezone).remove_configured_lineups().await {
        tracing::warn!(
            epg_id = epg.id,
            lineup_ids = ?epg.lineup_ids(),
            error = %error,
            "Failed to remove SchedulesDirect lineups on EPG delete"
        );
    }
    Ok(())
}
