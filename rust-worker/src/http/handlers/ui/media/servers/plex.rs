//! A media server's Plex Management tab (`getFormSections()['Plex Management']`): the
//! server's info and DVR sync check, its DVR tuners, libraries and recordings, with the
//! actions that register and remove tuners, refresh the guide, force a channel sync and scan
//! the libraries (`PlexManagementService`); and the Networks tab's playlist and EPG URLs.

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::time::Timestamp;
use serde_json::{Value, json};

use super::{PATH, find, timezone};
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{Action, Field, FormSection, FormTab, Icon, Tone, Variant, persistent_toast};
use crate::media::plex_dvr::{self, Waits};
use crate::models::{MediaServerIntegration, OutputCustomPlaylist, OutputMergedPlaylist, OutputPlaylist, User};
use crate::playlist::output::{self, auth, m3u::Environment};
use crate::proxy::media_server::Integration;
use crate::support::php_date_format;
use crate::support::settings::GeneralSettings;
use crate::support::url::rawurlencode;

/// The Plex columns of a Plex server (none for another type).
pub(super) async fn integration(server: &MediaServerIntegration) -> laravel::Result<Option<Integration>> {
    if server.kind != "plex" {
        return Ok(None);
    }
    Integration::query().find(server.id).await
}

/// `resolvePlaylistName()`: a playlist's name by its uuid, else the uuid.
async fn playlist_name(uuid: &str) -> laravel::Result<String> {
    if uuid.is_empty() {
        return Ok("-".to_owned());
    }
    Ok(output::resolve(uuid)
        .await?
        .map_or_else(|| uuid.to_owned(), |playlist| playlist.name))
}

/// The registered tuners: their device keys and playlist uuids.
fn tuners(plex: &Integration) -> Vec<(String, String)> {
    let items = match plex.plex_dvr_tuners.as_ref().map(|tuners| &tuners.0) {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(items)) => items.values().cloned().collect(),
        _ => Vec::new(),
    };
    let text = |tuner: &Value, key: &str| tuner.get(key).map(crate::support::json::to_string).unwrap_or_default();
    items
        .iter()
        .map(|tuner| (text(tuner, "device_key"), text(tuner, "playlist_uuid")))
        .collect()
}

fn has_dvr(plex: &Integration) -> bool {
    plex.plex_dvr_id
        .as_deref()
        .is_some_and(|id| !id.is_empty() && id != "0")
}

/// The tab: its toggle, and while Plex Management is on, what Plex reports.
pub(super) async fn tab(plex: &Integration) -> laravel::Result<FormTab> {
    let mut sections = vec![FormSection::new(
        Some("Plex Server Management"),
        vec![Field::toggle("plex_management_enabled", "Enable Plex Management")
            .help("When enabled, you can manage your Plex server from this integration.")],
    )
    .description("Manage your Plex server directly from m3u-editor - register DVR tuners, monitor sessions, and control libraries.")];

    if plex.plex_management_enabled {
        let info = match plex_dvr::server_info(plex).await {
            Ok(info) => Field::callout(
                "plex_server_info",
                Some("Server Info"),
                format!("{}\nVersion: {}\nPlatform: {}", info.name, info.version, info.platform),
                Tone::Info,
            ),
            Err(_) => Field::callout(
                "plex_server_info",
                Some("Server Info"),
                "Connection failed",
                Tone::Danger,
            ),
        };
        let report = plex_dvr::verify_sync(plex).await?;
        let mut status = report.summary.clone();
        if report.tuners > 0 && report.status != "error" && report.status != "not_configured" {
            status.push_str(&format!(
                "\nChannels: {}/{} in Plex\nEPG: {}/{} mapped",
                report.total_in_plex, report.total_channels, report.total_epg_mapped, report.total_channels
            ));
        }
        let tone = match report.status.as_str() {
            "ok" => Tone::Success,
            "error" => Tone::Danger,
            "not_configured" => Tone::Gray,
            _ => Tone::Warning,
        };
        sections.push(
            FormSection::new(
                None,
                vec![
                    info,
                    Field::callout("plex_sync_status", Some("DVR Sync Status"), status, tone),
                ],
            )
            .columns(2)
            .visible_when("plex_management_enabled"),
        );

        let mut tuner_fields = vec![
            if has_dvr(plex) {
                Field::callout(
                    "plex_dvr_status",
                    Some("DVR Status"),
                    format!("DVR registered (ID: {})", plex.plex_dvr_id.clone().unwrap_or_default()),
                    Tone::Success,
                )
            } else {
                Field::callout(
                    "plex_dvr_status",
                    Some("DVR Status"),
                    "No DVR tuner registered in Plex",
                    Tone::Warning,
                )
            },
            Field::callout(
                "plex_dvr_help",
                None,
                "This registers the playlist's HDHomeRun emulation endpoint as a DVR tuner in Plex.\nPlex will then use it for Live TV & DVR, including the channel guide (EPG).\nRequirements: The playlist must be accessible from the Plex server (same network or port-forwarded).",
                Tone::Gray,
            ),
        ];
        let registered = tuners(plex);
        if !registered.is_empty() {
            let mut lines = Vec::new();
            for (device_key, uuid) in &registered {
                lines.push(format!("{} - {device_key}", playlist_name(uuid).await?));
            }
            tuner_fields.push(Field::callout(
                "plex_tuners",
                Some("Registered Tuners"),
                lines.join("\n"),
                Tone::Gray,
            ));
        }
        sections.push(
            FormSection::new(Some("DVR / Live TV Tuner"), tuner_fields)
                .description("Register this playlist as an HDHomeRun tuner in Plex for Live TV & DVR.")
                .visible_when("plex_management_enabled"),
        );

        let libraries = match plex_dvr::libraries(plex).await {
            Ok(libraries) if !libraries.is_empty() => libraries
                .iter()
                .map(|library| {
                    let status = if library.refreshing { "Scanning..." } else { "Ready" };
                    format!("{} - {} - {status}", library.title, ucfirst(&library.kind))
                })
                .collect::<Vec<_>>()
                .join("\n"),
            Ok(_) => "No libraries found".to_owned(),
            Err(message) => format!("Error: {message}"),
        };
        sections.push(
            FormSection::new(
                Some("Libraries & Scanning"),
                vec![Field::callout(
                    "plex_libraries",
                    Some("Libraries"),
                    libraries,
                    Tone::Gray,
                )],
            )
            .description("Manage Plex libraries and trigger scans.")
            .visible_when("plex_management_enabled"),
        );

        let timezone = timezone().await?;
        let recordings = match plex_dvr::recordings(plex).await {
            Ok(recordings) if !recordings.is_empty() => recordings
                .iter()
                .map(|recording| {
                    // `date('Y-m-d H:i:s', $rec['createdAt'])`
                    let created = recording
                        .created_at
                        .and_then(|at| Timestamp::from_second(at).ok())
                        .map_or_else(
                            || "-".to_owned(),
                            |at| php_date_format::format(&at.to_zoned_datetime(timezone.clone()), "Y-m-d H:i:s"),
                        );
                    format!("{} - {} - {created}", recording.title, recording.kind)
                })
                .collect::<Vec<_>>()
                .join("\n"),
            Ok(_) => "No recordings found".to_owned(),
            Err(message) => format!("Error: {message}"),
        };
        sections.push(
            FormSection::new(
                Some("Recordings / DVR Subscriptions"),
                vec![Field::callout(
                    "plex_recordings",
                    Some("Scheduled Recordings"),
                    recordings,
                    Tone::Gray,
                )],
            )
            .description("View and manage Plex DVR recording subscriptions.")
            .visible_when("plex_management_enabled"),
        );
    }
    Ok(FormTab::new("plex", "Plex Management", sections).icon(Icon::Settings))
}

fn ucfirst(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// The Networks tab: the user's Networks playlist and EPG URLs, and how many are on.
pub(super) async fn networks_tab(server: &MediaServerIntegration, root: &str) -> laravel::Result<FormTab> {
    let count = laravel::db::table("networks")
        .filter(laravel::db::col("media_server_integration_id").eq(server.id) & laravel::db::col("enabled").eq(true))
        .count()
        .await?;
    let networks = format!("{count} {}", if count == 1 { "network" } else { "networks" });
    let root = root.trim_end_matches('/');
    Ok(FormTab::new(
        "networks",
        "Networks",
        vec![
            FormSection::new(
                Some("Networks (Pseudo-Live Channels)"),
                vec![
                    Field::display(
                        "networks_playlist_url",
                        "Networks Playlist URL",
                        format!("{root}/networks/{}/playlist.m3u", server.user_id),
                    )
                    .help("M3U playlist containing all your Networks as live channels"),
                    Field::display(
                        "networks_epg_url",
                        "Networks EPG URL",
                        format!("{root}/networks/{}/epg.xml", server.user_id),
                    )
                    .help("EPG data for your Networks"),
                    Field::display("networks_count", "Networks", networks)
                        .help("Create Networks in the Networks section to build pseudo-live channels"),
                ],
            )
            .description("Create live TV channels from your media server content"),
        ],
    )
    .icon(Icon::Tv))
}

/// The playlists a tuner may be registered for, less the registered ones: each with the HDHR
/// and EPG URLs Plex is to reach it on (`afterStateUpdated()`), and whether its TVG ID output
/// is the channel number.
struct TunerPlaylist {
    uuid: String,
    label: String,
    hdhr: String,
    epg: String,
    numbered: bool,
}

async fn tuner_playlists(user: &User, plex: &Integration, root: &str) -> laravel::Result<Vec<TunerPlaylist>> {
    let registered: Vec<String> = tuners(plex).into_iter().map(|(_, uuid)| uuid).collect();
    let mut candidates: Vec<(String, String)> = Vec::new();
    for playlist in OutputPlaylist::query()
        .filter(OutputPlaylist::user_id.eq(user.id))
        .get()
        .await?
    {
        candidates.push((playlist.uuid, format!("{} (Playlist)", playlist.name)));
    }
    for playlist in OutputCustomPlaylist::query()
        .filter(OutputCustomPlaylist::user_id.eq(user.id))
        .get()
        .await?
    {
        candidates.push((playlist.uuid, format!("{} (Custom)", playlist.name)));
    }
    for playlist in OutputMergedPlaylist::query()
        .filter(OutputMergedPlaylist::user_id.eq(user.id))
        .get()
        .await?
    {
        candidates.push((playlist.uuid, format!("{} (Merged)", playlist.name)));
    }
    let settings = GeneralSettings::load().await?;
    // `ProxyFacade::getBaseUrl()`: the URL override, else the request's root
    let base = Environment::new(root.trim_end_matches('/').to_owned(), settings).base_url;
    let now = fresh_timestamp().await?;
    let mut playlists = Vec::new();
    for (uuid, label) in candidates {
        if registered.contains(&uuid) {
            continue;
        }
        let Some(playlist) = output::resolve(&uuid).await? else {
            continue;
        };
        // The same login the playlist's own HDHR URL carries
        let login = match auth::output_credentials(&playlist, now).await? {
            Some(credentials) => format!(
                "/{}/{}",
                rawurlencode(&credentials.username),
                rawurlencode(&credentials.password)
            ),
            None => String::new(),
        };
        playlists.push(TunerPlaylist {
            hdhr: format!("{base}/{uuid}/hdhr{login}"),
            epg: format!("{base}/{uuid}/epg.xml"),
            numbered: matches!(playlist.numbering.id_channel_by, output::IdChannelBy::Number),
            uuid,
            label,
        });
    }
    Ok(playlists)
}

/// The page's Plex DVR menu: register and remove tuners, remove the DVR, refresh the guide,
/// force a channel sync and scan the libraries, each offered as the tab offered it.
pub(super) async fn actions(user: &User, plex: &Integration, root: &str) -> laravel::Result<Action> {
    let one = format!("{PATH}/{}/plex", plex.id);
    let registered = tuners(plex);
    let mut menu = Vec::new();

    let playlists = tuner_playlists(user, plex, root).await?;
    let mut playlist = Field::select(
        "playlist_uuid",
        "Playlist",
        playlists
            .iter()
            .map(|playlist| (playlist.uuid.clone(), playlist.label.clone())),
    )
    .required()
    .help("Select the playlist to use for HDHR/EPG endpoints.");
    for candidate in &playlists {
        playlist = playlist.sets_on_change(
            Some(json!(candidate.uuid)),
            &[
                ("hdhr_base_url", json!(candidate.hdhr)),
                ("epg_url", json!(candidate.epg)),
            ],
        );
    }
    let unnumbered: Vec<&str> = playlists
        .iter()
        .filter(|playlist| !playlist.numbered)
        .map(|playlist| playlist.uuid.as_str())
        .collect();
    menu.push(
        Action::post(
            "add_tuner",
            if has_dvr(plex) { "Add Tuner" } else { "Register DVR Tuner in Plex" },
            format!("{one}/add-tuner"),
        )
        .icon(Icon::Plus)
        .confirm(
            "Register HDHomeRun Tuner",
            Some("This will register the playlist's HDHR endpoint as a DVR tuner in Plex and configure the EPG guide. The HDHR URL must be reachable from your Plex server."),
            "Confirm",
        )
        .field(playlist)
        .field(
            Field::callout(
                "tvg_id_warning",
                None,
                "This playlist's TVG ID output is not set to \"Channel Number\". For HDHR/Plex DVR to match EPG correctly, set the playlist's \"Preferred TVG ID output\" to \"Channel Number\".",
                Tone::Warning,
            )
            .visible_when_equals("playlist_uuid", json!(unnumbered)),
        )
        .field(
            Field::text("hdhr_base_url", "HDHR Base URL")
                .required()
                .help("This URL must be reachable from your Plex server. Uses the Proxy URL Override or APP_URL. Adjust if Plex reaches m3u-editor via a different address (e.g. Docker internal IP)."),
        )
        .field(
            Field::text("epg_url", "EPG URL")
                .required()
                .help("XMLTV EPG guide URL. Must also be reachable from Plex. Adjust if needed."),
        )
        .field(
            Field::text("dvr_country", "Country Code")
                .required()
                .default("us")
                .help("ISO country code for the DVR guide (e.g. us, de, gb)."),
        )
        .field(
            Field::text("dvr_language", "Language Code")
                .required()
                .default("en")
                .help("ISO language code for the DVR guide (e.g. en, de, fr)."),
        ),
    );

    if !registered.is_empty() {
        let mut options = Vec::new();
        for (device_key, uuid) in &registered {
            options.push((
                device_key.clone(),
                format!("{} ({device_key})", playlist_name(uuid).await?),
            ));
        }
        menu.push(
            Action::post("remove_tuner", "Remove Tuner", format!("{one}/remove-tuner"))
                .icon(Icon::CircleMinus)
                .variant(Variant::Destructive)
                .confirm(
                    "Remove Tuner",
                    Some("Select a tuner to remove from the DVR. If it is the last tuner, the entire DVR will be removed."),
                    "Confirm",
                )
                .field(Field::select("device_key", "Tuner", options).required()),
        );
    }
    if has_dvr(plex) {
        menu.push(
            Action::post("remove_dvr", "Remove Entire DVR", format!("{one}/remove-dvr"))
                .icon(Icon::Trash2)
                .variant(Variant::Destructive)
                .confirm(
                    "Remove DVR",
                    Some(
                        "This will remove the entire DVR and all tuners from Plex. Live TV & DVR will no longer work.",
                    ),
                    "Confirm",
                ),
        );
        menu.push(
            Action::post("refresh_guide", "Refresh EPG Guide", format!("{one}/refresh-guide"))
                .icon(Icon::RefreshCw)
                .confirm(
                    "Refresh EPG Guide",
                    Some("This will trigger Plex to re-fetch your EPG guide data and configure automatic refreshes."),
                    "Confirm",
                ),
        );
    }
    if !registered.is_empty() {
        menu.push(Action::post("force_sync", "Force Sync Channels", format!("{one}/force-sync")).icon(Icon::Repeat));
    }
    menu.push(
        Action::post("scan_libraries", "Scan All Libraries", format!("{one}/scan-libraries"))
            .icon(Icon::Search)
            .confirm(
                "Scan All Libraries",
                Some("Are you sure you would like to do this?"),
                "Confirm",
            ),
    );
    Ok(Action::group("plex", "Plex DVR", menu).icon(Icon::Tv))
}

/// The server's Plex columns, for a Plex server with Plex Management on.
async fn managed(user: &User, id: i64) -> laravel::Result<Integration> {
    let server = find(user, id).await?;
    let plex = integration(&server).await?.or_abort(404)?;
    laravel::abort_if(!plex.plex_management_enabled, 404)?;
    Ok(plex)
}

/// A Plex result as the tab's persistent notifications show it.
fn notify(result: Result<String, String>, success: &str, failure: &str) -> laravel::Result<Redirect> {
    match result {
        Ok(message) => persistent_toast("success", success, Some(&message))?,
        Err(message) => persistent_toast("danger", failure, Some(&message))?,
    }
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct AddTuner {
    #[validate(required, label = "Playlist")]
    playlist_uuid: String,
    #[validate(required, label = "HDHR Base URL")]
    hdhr_base_url: String,
    #[validate(required, label = "EPG URL")]
    epg_url: String,
    #[validate(required, max_length(5), label = "Country Code")]
    dvr_country: String,
    #[validate(required, max_length(5), label = "Language Code")]
    dvr_language: String,
}

/// "Register DVR Tuner in Plex" (`addDvrDevice()`).
pub async fn add_tuner(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<AddTuner>,
) -> laravel::Result<Redirect> {
    let plex = managed(&user, id).await?;
    // Only one of the user's own playlists (the select offered no others)
    let playlist = output::resolve(&input.playlist_uuid).await?;
    laravel::abort_if(playlist.is_none_or(|playlist| playlist.user_id != user.id), 404)?;
    let result = plex_dvr::add_device(
        &plex,
        &input.hdhr_base_url,
        &input.epg_url,
        &input.dvr_country,
        &input.dvr_language,
        &input.playlist_uuid,
        Waits::PLEX,
    )
    .await;
    notify(result, "Tuner Registered", "Registration Failed")
}

#[laravel::input]
#[validate(anyone)]
pub struct RemoveTuner {
    #[validate(required, label = "Tuner")]
    device_key: String,
}

/// "Remove Tuner" (`removeTuner()`).
pub async fn remove_tuner(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<RemoveTuner>,
) -> laravel::Result<Redirect> {
    let plex = managed(&user, id).await?;
    let result = plex_dvr::remove_tuner(&plex, &input.device_key).await;
    notify(result, "Tuner Removed", "Removal Failed")
}

/// "Remove Entire DVR" (`removeDvr()`).
pub async fn remove_dvr(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let plex = managed(&user, id).await?;
    let dvr_id = plex.plex_dvr_id.clone().filter(|_| has_dvr(&plex)).or_abort(404)?;
    let result = plex_dvr::remove_dvr(&plex, &dvr_id).await;
    notify(result, "DVR Removed", "Removal Failed")
}

/// "Refresh EPG Guide" (`refreshGuides()`).
pub async fn refresh_guide(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let plex = managed(&user, id).await?;
    if !has_dvr(&plex) {
        persistent_toast("warning", "Not Configured", Some("Register a DVR tuner first."))?;
        return Ok(Redirect::back());
    }
    let result = plex_dvr::refresh_guides(&plex).await;
    notify(result, "Guide Refreshed", "Refresh Failed")
}

/// "Force Sync Channels" (`syncDvrChannels()`).
pub async fn force_sync(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let plex = managed(&user, id).await?;
    let outcome = plex_dvr::sync_channels(&plex, Waits::PLEX).await;
    if outcome.success {
        let title = if outcome.changed {
            "Channels Synced"
        } else {
            "Already In Sync"
        };
        persistent_toast("success", title, Some(&outcome.message))?;
    } else {
        persistent_toast("danger", "Sync Failed", Some(&outcome.message))?;
    }
    Ok(Redirect::back())
}

/// "Scan All Libraries" (`scanAllLibraries()`).
pub async fn scan_libraries(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let plex = managed(&user, id).await?;
    let result = plex_dvr::scan_all_libraries(&plex).await;
    notify(result, "Scan Started", "Scan Failed")
}
