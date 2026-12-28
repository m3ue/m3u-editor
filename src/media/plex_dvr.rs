//! `PlexManagementService`: a Plex DVR's channel map brought in line with the HDHR lineup of
//! each playlist registered as one of its tuners (`syncDvrChannels()`), and the Plex
//! Management tab's server info, DVR check, tuner registration and removal, guide refresh,
//! libraries and recordings.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use laravel::http::client::{self, PendingRequest, Response};
use laravel::model::update;
use laravel::time::ToSpan;
use serde_json::Value;

use crate::playlist::output;
use crate::proxy::media_server::Integration;
use crate::support::network_guard::tuner_request;
use crate::support::url::{console_root, rawurlencode, urlencode};
use crate::support::{app_time, json, settings::GeneralSettings};

/// The waits Plex needs after the guide refresh and the device scan it runs asynchronously
/// (`sleep(8)` and `sleep(3)`); tests skip them.
#[derive(Debug, Clone, Copy)]
pub struct Waits {
    pub guide_refresh: Duration,
    pub device_scan: Duration,
}

impl Waits {
    pub const PLEX: Self = Self {
        guide_refresh: Duration::from_secs(8),
        device_scan: Duration::from_secs(3),
    };
    pub const NONE: Self = Self {
        guide_refresh: Duration::ZERO,
        device_scan: Duration::ZERO,
    };
}

/// A sync's result: `{success, message, mapped_channels, changed}`.
#[derive(Debug, PartialEq)]
pub struct Outcome {
    pub success: bool,
    pub message: String,
    pub mapped_channels: usize,
    pub changed: bool,
}

impl Outcome {
    fn failed(message: impl Into<String>) -> Self {
        Self {
            success: false,
            message: message.into(),
            mapped_channels: 0,
            changed: false,
        }
    }

    fn synced(message: impl Into<String>, mapped_channels: usize, changed: bool) -> Self {
        Self {
            success: true,
            message: message.into(),
            mapped_channels,
            changed,
        }
    }
}

/// `syncDvrChannels()`: the guide refreshed first so Plex matches against fresh XMLTV data,
/// then each tuner's channel map synced.
pub async fn sync_channels(integration: &Integration, waits: Waits) -> Outcome {
    let tuners = integration
        .plex_dvr_tuners
        .as_ref()
        .map(|tuners| tuners.0.clone())
        .unwrap_or(Value::Null);
    let dvr_id = integration.plex_dvr_id.clone().unwrap_or_default();
    if !truthy(&dvr_id) || !json::truthy(&tuners) {
        return Outcome::failed("DVR not fully configured. Register a DVR tuner first.");
    }
    let plex = Plex { integration };
    if !plex.dvr_exists(&dvr_id).await {
        return Outcome::failed(
            "DVR no longer exists in Plex. Local state has been cleaned up. Please re-register the DVR tuner.",
        );
    }

    // Plex re-fetches the XMLTV guide before HDHR channels are matched to its lineup
    let guide_refreshed = matches!(
        plex.send(plex.request("POST", "/butler/RefreshEPGGuides")).await,
        Ok(response) if response.successful()
    );
    if guide_refreshed {
        laravel::task::sleep(waits.guide_refresh).await;
    }

    let mut total_mapped = 0;
    let mut any_changed = false;
    let mut errors = Vec::new();
    for tuner in items(&tuners) {
        let device_key = tuner.get("device_key").filter(|key| json::truthy(key));
        let playlist_uuid = tuner.get("playlist_uuid").filter(|uuid| json::truthy(uuid));
        let (Some(device_key), Some(playlist_uuid)) = (device_key, playlist_uuid) else {
            continue;
        };
        let playlist_uuid = json::to_string(playlist_uuid);
        let result = plex
            .sync_tuner(&json::to_string(device_key), &playlist_uuid, &tuners, waits)
            .await;
        if result.success {
            total_mapped += result.mapped_channels;
            any_changed |= result.changed;
        } else {
            errors.push(format!("{playlist_uuid}: {}", result.message));
        }
    }

    if !errors.is_empty() && total_mapped == 0 {
        return Outcome::failed(errors.join("; "));
    }
    let tuner_count = items(&tuners).len();
    let mut message = if any_changed {
        format!("{total_mapped} channels synced across {tuner_count} tuner(s)")
    } else {
        format!("{total_mapped} channels in sync across {tuner_count} tuner(s)")
    };
    if guide_refreshed {
        message.push_str(" - EPG refresh triggered");
    }
    Outcome::synced(message, total_mapped, any_changed)
}

struct Plex<'a> {
    integration: &'a Integration,
}

impl Plex<'_> {
    /// `client()`: the server's base URL, a 30 second timeout, the token and client headers.
    /// `withBody('')` for a POST or PUT, as Plex takes their parameters in the query string.
    fn request(&self, method: &str, path: &str) -> PendingRequest {
        let integration = self.integration;
        let url = format!("{}{path}", integration.base_url());
        let request = match method {
            "POST" => client::post(url).body("", "application/json"),
            "PUT" => client::put(url).body("", "application/json"),
            "DELETE" => client::delete(url),
            _ => client::get(url),
        };
        request
            .timeout(30.seconds())
            .header("X-Plex-Token", integration.api_key.clone().unwrap_or_default())
            .header("Accept", "application/json")
            .header("X-Plex-Client-Identifier", "m3u-editor")
            .header("X-Plex-Product", "m3u-editor")
    }

    async fn send(&self, request: PendingRequest) -> Result<Response, client::Error> {
        self.integration.guarded(request).await.send().await
    }

    async fn get(&self, path: &str) -> Result<Response, client::Error> {
        self.send(self.request("GET", path)).await
    }

    /// `/livetv/dvrs`'s DVRs (`json('MediaContainer.Dvr', [])`).
    async fn dvrs(&self) -> Result<Option<Value>, client::Error> {
        let response = self.get("/livetv/dvrs").await?;
        Ok(response.successful().then(|| {
            body(&response)
                .pointer("/MediaContainer/Dvr")
                .cloned()
                .unwrap_or(Value::Null)
        }))
    }

    /// `verifyDvrExists()`: a DVR Plex no longer has is forgotten locally. Plex not answering
    /// counts as the DVR still being there.
    async fn dvr_exists(&self, dvr_id: &str) -> bool {
        let Ok(Some(dvrs)) = self.dvrs().await else {
            return true;
        };
        if items(&dvrs).iter().any(|dvr| php_string(dvr.get("key")) == dvr_id) {
            return true;
        }
        tracing::warn!(
            integration_id = self.integration.id,
            dvr_id,
            "PlexManagementService: DVR no longer exists in Plex, cleaning up"
        );
        let stamp = match GeneralSettings::load().await {
            Ok(settings) => app_time::to_second(app_time::now(&settings.timezone())),
            Err(_) => return true,
        };
        let cleared = update!(Integration::query().filter(Integration::id.eq(self.integration.id)) {
            plex_dvr_id: None::<String>,
            plex_dvr_tuners: None::<laravel::db::Json<Value>>,
            updated_at: Some(stamp)
        })
        .await;
        cleared.is_err()
    }

    /// `syncDvrChannelsForTuner()`: any failure is the tuner's message.
    async fn sync_tuner(&self, device_key: &str, playlist_uuid: &str, tuners: &Value, waits: Waits) -> Outcome {
        match self.try_sync_tuner(device_key, playlist_uuid, tuners, waits).await {
            Ok(outcome) => outcome,
            Err(error) => {
                tracing::error!(
                    integration_id = self.integration.id,
                    device_key,
                    error = %error,
                    "PlexManagementService: Failed to sync DVR channels for tuner"
                );
                Outcome::failed(error.to_string())
            }
        }
    }

    async fn try_sync_tuner(
        &self,
        device_key: &str,
        playlist_uuid: &str,
        tuners: &Value,
        waits: Waits,
    ) -> laravel::Result<Outcome> {
        // The playlist's URLs are resolved at most once, for the HDHR and the EPG fallbacks
        let mut resolved = None;

        // The tuner's stored HDHR URL (the network path its registration verified), else the
        // playlist's own for a legacy tuner
        let hdhr_base_url = match stored_hdhr_base_url(tuners, device_key, playlist_uuid) {
            Some(url) => Some(url),
            None => playlist_urls(&mut resolved, playlist_uuid)
                .await?
                .and_then(|urls| urls.hdhr),
        };
        let Some(hdhr_base_url) = hdhr_base_url.filter(|url| truthy(url)) else {
            return Ok(Outcome::failed("Could not resolve playlist HDHR URL."));
        };

        let lineup_url = format!("{}/lineup.json", hdhr_base_url.trim_end_matches('/'));
        let lineup_response = tuner_request(client::get(lineup_url), Some(self.integration.user_id))
            .await
            .timeout(15.seconds())
            .send()
            .await?;
        if !lineup_response.successful() {
            return Ok(Outcome::failed(format!(
                "Could not fetch HDHR lineup (HTTP {})",
                lineup_response.status().as_u16()
            )));
        }
        let hdhr_lineup = body(&lineup_response);
        if !hdhr_lineup.is_array() && !hdhr_lineup.is_object() {
            return Ok(Outcome::failed("HDHR lineup response is not a valid array"));
        }

        let lineup_id = match self.dvr_lineup_id().await {
            Some(id) => id,
            None => {
                let Some(epg_url) = playlist_urls(&mut resolved, playlist_uuid)
                    .await?
                    .and_then(|urls| urls.epg)
                    .filter(|url| truthy(url))
                else {
                    return Ok(Outcome::failed("Could not resolve playlist EPG URL."));
                };
                let lineup_id = lineup_id(&epg_url);
                tracing::warn!(
                    integration_id = self.integration.id,
                    fallback_lineup_id = lineup_id,
                    "PlexManagementService: Could not get lineup ID from DVR, using fallback"
                );
                lineup_id
            }
        };

        // Plex re-scans the device for renumbered channels, asynchronously
        self.refresh_lineup_device(device_key).await;
        laravel::task::sleep(waits.device_scan).await;

        let lineup_channels = self
            .send(
                self.request("GET", "/livetv/epg/lineupchannels")
                    .query([("lineup", lineup_id.as_str())]),
            )
            .await?;
        if !lineup_channels.successful() {
            tracing::warn!(
                integration_id = self.integration.id,
                device_key,
                lineup_id,
                status = lineup_channels.status().as_u16(),
                "PlexManagementService: Failed to fetch lineup channels"
            );
            return Ok(Outcome::failed(format!(
                "Failed to fetch lineup channels from Plex (HTTP {})",
                lineup_channels.status().as_u16()
            )));
        }
        let container = body(&lineup_channels)
            .pointer("/MediaContainer")
            .cloned()
            .unwrap_or(Value::Null);
        let channel_map = ChannelMap::build(&hdhr_lineup, &container, self.integration.id);
        if channel_map.enabled_ids.is_empty() {
            return Ok(Outcome::synced("No channels to map (lineup may be empty)", 0, false));
        }

        // The device's current mapping, from the grabber devices and the DVRs' devices
        let grabber_devices = match self.get("/media/grabbers/devices").await {
            Ok(response) if response.successful() => body(&response)
                .pointer("/MediaContainer/Device")
                .cloned()
                .unwrap_or(Value::Null),
            _ => Value::Null,
        };
        let dvrs = self.get("/livetv/dvrs").await?;
        let dvrs = body(&dvrs)
            .pointer("/MediaContainer/Dvr")
            .cloned()
            .unwrap_or(Value::Null);
        let devices = flatten_devices(&grabber_devices, &dvrs);
        let current = devices
            .iter()
            .find(|device| device.get("key").and_then(Value::as_str) == Some(device_key));
        let mut current_ids = current.map(mapped_ids).unwrap_or_default();
        let mut desired_ids = channel_map.enabled_ids.clone();
        current_ids.sort();
        desired_ids.sort();
        if current_ids == desired_ids {
            return Ok(Outcome::synced(
                format!("{} channels in sync", desired_ids.len()),
                desired_ids.len(),
                false,
            ));
        }

        let path = format!(
            "/media/grabbers/devices/{device_key}/channelmap?{}",
            channel_map.query()
        );
        let updated = self.send(self.request("PUT", &path)).await?;
        if !updated.successful() {
            return Ok(Outcome::failed(format!(
                "Failed to update channel map (HTTP {})",
                updated.status().as_u16()
            )));
        }
        tracing::info!(
            integration_id = self.integration.id,
            device_key,
            playlist_uuid,
            previous_count = current_ids.len(),
            new_count = desired_ids.len(),
            "PlexManagementService: Channel map updated"
        );
        Ok(Outcome::synced(
            format!(
                "{} channels synced to Plex (was {})",
                desired_ids.len(),
                current_ids.len()
            ),
            desired_ids.len(),
            true,
        ))
    }

    /// `refreshLineupDevice()`: the device's scan, else the DVR's. Best effort.
    async fn refresh_lineup_device(&self, device_key: &str) {
        let scan = |path: String| self.send(self.request("POST", &path));
        match scan(format!("/media/grabbers/devices/{device_key}/scan")).await {
            Ok(response) if response.successful() => {}
            Ok(_) => {
                if let Some(dvr_id) = self.integration.plex_dvr_id.as_deref().filter(|id| truthy(id)) {
                    let _ = scan(format!("/livetv/dvrs/{dvr_id}/scan")).await;
                }
            }
            Err(error) => tracing::debug!(
                device_key,
                error = %error,
                "PlexManagementService: Lineup device refresh failed (non-critical)"
            ),
        }
    }

    /// `getDvrLineupId()`: the DVR's XMLTV lineup, by its title, then its provider, then the
    /// DVR's top-level `lineup`.
    async fn dvr_lineup_id(&self) -> Option<String> {
        let dvr_id = self.integration.plex_dvr_id.clone().unwrap_or_default();
        if !truthy(&dvr_id) {
            return None;
        }
        let dvrs = match self.dvrs().await {
            Ok(Some(dvrs)) => dvrs,
            Ok(None) => return None,
            Err(error) => {
                tracing::warn!(
                    integration_id = self.integration.id,
                    error = %error,
                    "PlexManagementService: Failed to fetch DVR lineup ID"
                );
                return None;
            }
        };
        let selected = items(&dvrs)
            .into_iter()
            .find(|dvr| php_string(dvr.get("key")) == dvr_id)?;

        let entries = match selected.get("Lineup") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(entries)) => entries.iter().collect(),
            Some(Value::Object(entry)) if entry.is_empty() => Vec::new(),
            Some(entry) => vec![entry],
        };
        let field = |entry: &Value, key: &str| php_string(entry.get(key)).trim().to_owned();
        let entries: Vec<&Value> = entries.into_iter().filter(|entry| entry.is_object()).collect();
        for entry in &entries {
            let (title, id) = (field(entry, "title"), field(entry, "id"));
            if truthy(&title) && truthy(&id) && title.to_lowercase().contains("xmltv") {
                return Some(id);
            }
        }
        for entry in &entries {
            let id = field(entry, "id");
            if truthy(&id) && id.contains("tv.plex.providers.epg.xmltv") {
                return Some(id);
            }
        }
        let top_level = field(selected, "lineup");
        truthy(&top_level).then_some(top_level)
    }
}

/// `resolvePlaylistUrls()`: the playlist's shared URLs, as `getUrls()` gives them, looked
/// up once into `resolved`.
async fn playlist_urls(
    resolved: &mut Option<Option<output::urls::Urls>>,
    uuid: &str,
) -> laravel::Result<Option<output::urls::Urls>> {
    if resolved.is_none() {
        let urls = match output::resolve(uuid).await? {
            Some(playlist) => {
                let now = app_time::now(&GeneralSettings::load().await?.timezone());
                output::urls::urls(&playlist, &console_root(), now).await?
            }
            None => None,
        };
        *resolved = Some(urls);
    }
    Ok(resolved.clone().flatten())
}

/// `getStoredHdhrBaseUrl()`: the HDHR URL stored on the tuner entry at registration.
fn stored_hdhr_base_url(tuners: &Value, device_key: &str, playlist_uuid: &str) -> Option<String> {
    items(tuners).into_iter().find_map(|tuner| {
        let url = tuner.get("hdhr_base_url").filter(|url| json::truthy(url))?;
        (tuner.get("device_key").and_then(Value::as_str) == Some(device_key)
            && tuner.get("playlist_uuid").and_then(Value::as_str) == Some(playlist_uuid))
        .then(|| json::to_string(url))
    })
}

/// `buildLineupId()` for the editor's guide title.
fn lineup_id(epg_url: &str) -> String {
    format!(
        "lineup://tv.plex.providers.epg.xmltv/{}#{}",
        rawurlencode(epg_url),
        rawurlencode("m3u-editor XMLTV Guide")
    )
}

/// The channel map Plex is sent (`buildChannelMapPayload()`): each HDHR channel's Plex lineup
/// identifier by its number, the number itself when Plex has no such channel.
struct ChannelMap {
    enabled_ids: Vec<String>,
}

impl ChannelMap {
    fn build(hdhr_lineup: &Value, lineup_channels: &Value, integration_id: i64) -> Self {
        let mut numbers: HashMap<String, String> = HashMap::new();
        let mut plex_numbers = Vec::new();
        for channel in lineup_channel_entries(lineup_channels) {
            let number = first_string(channel, &["channelVcn", "Number", "number"]);
            let identifier = first_string(channel, &["identifier", "lineupIdentifier", "Id", "id"]);
            if truthy(&number) && truthy(&identifier) {
                if !numbers.contains_key(&number) {
                    plex_numbers.push(number.clone());
                }
                numbers.insert(number, identifier);
            }
        }

        let mut enabled_ids = Vec::new();
        let mut unmatched = Vec::new();
        let mut seen = HashSet::new();
        let mut matched = 0;
        for channel in items(hdhr_lineup) {
            if !channel.is_object() {
                continue;
            }
            let guide_number = first_string(channel, &["GuideNumber", "channel_number"]);
            if !truthy(&guide_number) {
                continue;
            }
            let id = match numbers.get(&guide_number) {
                Some(identifier) => {
                    matched += 1;
                    identifier.clone()
                }
                None => {
                    unmatched.push(guide_number.clone());
                    guide_number
                }
            };
            if seen.insert(id.clone()) {
                enabled_ids.push(id);
            }
        }

        // Numbers Plex doesn't know usually mean its XMLTV guide data is stale
        if !unmatched.is_empty() && !numbers.is_empty() {
            tracing::warn!(
                integration_id,
                matched,
                unmatched = unmatched.len(),
                plex_lineup_numbers_sample = ?&plex_numbers[..plex_numbers.len().min(5)],
                hdhr_unmatched_numbers_sample = ?&unmatched[..unmatched.len().min(5)],
                "PlexManagementService: HDHR/lineup channel number mismatch - Plex may have stale EPG guide data"
            );
        }
        Self { enabled_ids }
    }

    /// The payload as `http_build_query()` writes it.
    fn query(&self) -> String {
        let mut pairs = vec![format!("channelsEnabled={}", urlencode(&self.enabled_ids.join(",")))];
        for id in &self.enabled_ids {
            let id_value = urlencode(id);
            pairs.push(format!(
                "{}={id_value}",
                urlencode(&format!("channelMappingByKey[{id}]"))
            ));
            pairs.push(format!("{}={id_value}", urlencode(&format!("channelMapping[{id}]"))));
        }
        pairs.join("&")
    }
}

/// `extractLineupChannels()`: `MediaContainer.Lineup[].Channel[]`, or an older Plex's flat
/// `Channel` list.
fn lineup_channel_entries(container: &Value) -> Vec<&Value> {
    let lineups = container.get("Lineup").unwrap_or(&Value::Null);
    if !lineups.is_null() && !lineups.is_array() && !lineups.is_object() {
        return Vec::new();
    }
    if !json::truthy(lineups) {
        return match container.get("Channel") {
            Some(Value::Array(channels)) => channels.iter().collect(),
            Some(channel @ Value::Object(_)) => vec![channel],
            _ => Vec::new(),
        };
    }
    wrapped(lineups)
        .into_iter()
        .filter_map(|lineup| match lineup.get("Channel") {
            Some(channels @ (Value::Array(_) | Value::Object(_))) => Some(wrapped(channels)),
            _ => None,
        })
        .flatten()
        .filter(|channel| channel.is_array() || channel.is_object())
        .collect()
}

/// `flattenAllDevices()`: the grabber devices, then each DVR's own (parented to the DVR),
/// once per key.
fn flatten_devices(grabber_devices: &Value, dvrs: &Value) -> Vec<Value> {
    let mut devices = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |device: Value, devices: &mut Vec<Value>| {
        let key = php_string(device.get("key"));
        if truthy(&key) && seen.insert(key) {
            devices.push(device);
        }
    };
    for device in items(grabber_devices) {
        if device.is_object() {
            add(device.clone(), &mut devices);
        }
    }
    for dvr in items(dvrs) {
        if !dvr.is_object() {
            continue;
        }
        let dvr_key = dvr.get("key").filter(|key| json::truthy(key));
        for device in dvr.get("Device").map(items).unwrap_or_default() {
            let Value::Object(fields) = device else {
                continue;
            };
            let mut device = fields.clone();
            if let Some(dvr_key) = dvr_key
                && device.get("parentID").is_none_or(Value::is_null)
            {
                device.insert("parentID".into(), dvr_key.clone());
            }
            add(Value::Object(device), &mut devices);
        }
    }
    devices
}

/// `extractChannelMappingIds()`: the identifiers the device maps now, the disabled ones left
/// out.
fn mapped_ids(device: &Value) -> Vec<String> {
    let mappings = device.get("ChannelMapping").map(wrapped_or_items).unwrap_or_default();
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    for mapping in mappings {
        if !mapping.is_object() {
            continue;
        }
        let enabled = match mapping.get("enabled") {
            None | Some(Value::Null) => "1".to_owned(),
            Some(enabled) => json::to_string(enabled).trim().to_owned(),
        };
        if enabled == "0" || enabled == "false" {
            continue;
        }
        let identifier = first_string(mapping, &["lineupIdentifier", "channelKey"]);
        if truthy(&identifier) && seen.insert(identifier.clone()) {
            ids.push(identifier);
        }
    }
    ids
}

/// A response's decoded body, `null` when it isn't JSON.
fn body(response: &Response) -> Value {
    response.json::<Value>().unwrap_or(Value::Null)
}

/// What `foreach` walks over: a list's items or an object's values.
fn items(value: &Value) -> Vec<&Value> {
    match value {
        Value::Array(items) => items.iter().collect(),
        Value::Object(fields) => fields.values().collect(),
        _ => Vec::new(),
    }
}

/// A list as is, a single (associative) entry wrapped as one.
fn wrapped(value: &Value) -> Vec<&Value> {
    match value {
        Value::Array(items) => items.iter().collect(),
        Value::Object(fields) if fields.is_empty() => Vec::new(),
        entry @ Value::Object(_) => vec![entry],
        _ => Vec::new(),
    }
}

/// `ChannelMapping`'s shapes: a list, one entry, or anything else walked as `foreach` would.
fn wrapped_or_items(value: &Value) -> Vec<&Value> {
    match value {
        Value::Object(fields) if !fields.is_empty() => vec![value],
        other => items(other),
    }
}

/// `trim((string) ($entry[a] ?? $entry[b] ?? ... ?? ''))`.
fn first_string(entry: &Value, keys: &[&str]) -> String {
    let value = keys
        .iter()
        .find_map(|key| entry.get(*key).filter(|value| !value.is_null()));
    php_string(value).trim().to_owned()
}

/// `(string) ($value ?? '')`.
fn php_string(value: Option<&Value>) -> String {
    value.map(json::to_string).unwrap_or_default()
}

/// A string's PHP truthiness (`""` and `"0"` are false).
fn truthy(value: &str) -> bool {
    !value.is_empty() && value != "0"
}

/// `getServerInfo()`'s server: its name, version and platform.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerInfo {
    pub name: String,
    pub version: String,
    pub platform: String,
}

/// `getServerInfo()`.
pub async fn server_info(integration: &Integration) -> Result<ServerInfo, String> {
    let plex = Plex { integration };
    let response = plex.get("/").await.map_err(|error| error.to_string())?;
    if !response.successful() {
        return Err(format!("Server returned status: {}", response.status().as_u16()));
    }
    let body = body(&response);
    let field = |key: &str| {
        body.pointer(&format!("/MediaContainer/{key}"))
            .filter(|value| !value.is_null())
            .map_or_else(|| "Unknown".to_owned(), json::to_string)
    };
    Ok(ServerInfo {
        name: field("friendlyName"),
        version: field("version"),
        platform: field("platform"),
    })
}

/// `verifyDvrSync()`'s report: its status (`not_configured`, `error`, `ok` or `warning`),
/// summary and totals.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SyncReport {
    pub status: String,
    pub summary: String,
    pub tuners: usize,
    pub total_channels: usize,
    pub total_in_plex: usize,
    pub total_epg_mapped: usize,
}

/// `verifyDvrSync()`: whether every tuner's HDHR channels are in Plex and mapped to its guide.
pub async fn verify_sync(integration: &Integration) -> laravel::Result<SyncReport> {
    let tuners = integration
        .plex_dvr_tuners
        .as_ref()
        .map(|tuners| tuners.0.clone())
        .unwrap_or(Value::Null);
    let dvr_id = integration.plex_dvr_id.clone().unwrap_or_default();
    if !truthy(&dvr_id) || !json::truthy(&tuners) {
        return Ok(SyncReport {
            status: "not_configured".into(),
            summary: "No DVR tuner registered yet.".into(),
            ..SyncReport::default()
        });
    }
    let plex = Plex { integration };
    if !plex.dvr_exists(&dvr_id).await {
        return Ok(SyncReport {
            status: "error".into(),
            summary: "DVR no longer exists in Plex. Please re-register the tuner.".into(),
            ..SyncReport::default()
        });
    }
    let lineup = plex.dvr_lineup_id().await;

    // The DVR's enabled channels (`getDvrChannels()`)
    let mut plex_numbers = Vec::new();
    if let Ok(response) = plex.get(&format!("/livetv/dvrs/{dvr_id}")).await
        && response.successful()
    {
        let body = body(&response);
        let dvr = body
            .pointer("/MediaContainer/Dvr/0")
            .or_else(|| body.pointer("/MediaContainer/Dvr"));
        for device in dvr
            .map(|dvr| wrapped(dvr.get("Device").unwrap_or(&Value::Null)))
            .unwrap_or_default()
        {
            for mapping in wrapped(device.get("ChannelMapping").unwrap_or(&Value::Null)) {
                let enabled = php_string(mapping.get("enabled"));
                let enabled = if mapping.get("enabled").is_none() {
                    "1".to_owned()
                } else {
                    enabled
                };
                let number = php_string(mapping.get("channelKey"));
                if !matches!(enabled.trim(), "0" | "false") && truthy(&number) {
                    plex_numbers.push(number);
                }
            }
        }
    }

    // The guide's channel numbers
    let mut lineup_numbers = Vec::new();
    if let Some(lineup) = lineup {
        let path = format!("/livetv/epg/lineupchannels?lineup={}", urlencode(&lineup));
        if let Ok(response) = plex.get(&path).await
            && response.successful()
        {
            let container = body(&response).get("MediaContainer").cloned().unwrap_or(Value::Null);
            for channel in lineup_channel_entries(&container) {
                let number = first_string(channel, &["channelVcn", "Number", "number"]);
                if !number.is_empty() {
                    lineup_numbers.push(number);
                }
            }
        }
    }

    let mut resolved;
    let mut all_in_sync = true;
    let mut report = SyncReport::default();
    let mut total_missing = 0;
    for tuner in items(&tuners) {
        let Some(playlist_uuid) = tuner.get("playlist_uuid").filter(|uuid| json::truthy(uuid)) else {
            continue;
        };
        let playlist_uuid = json::to_string(playlist_uuid);
        let device_key = tuner
            .get("device_key")
            .filter(|key| !key.is_null())
            .map(json::to_string);
        report.tuners += 1;
        resolved = None;
        let hdhr = match device_key
            .as_deref()
            .and_then(|key| stored_hdhr_base_url(&tuners, key, &playlist_uuid))
        {
            Some(url) => Some(url),
            None => playlist_urls(&mut resolved, &playlist_uuid)
                .await?
                .and_then(|urls| urls.hdhr),
        };
        let Some(hdhr) = hdhr.filter(|url| truthy(url)) else {
            all_in_sync = false;
            continue;
        };
        let mut hdhr_count = 0;
        let mut hdhr_numbers = Vec::new();
        if let Ok(response) = tuner_request(
            client::get(format!("{}/lineup.json", hdhr.trim_end_matches('/'))),
            Some(integration.user_id),
        )
        .await
        .timeout(10.seconds())
        .send()
        .await
            && response.successful()
            && let Value::Array(channels) = body(&response)
        {
            hdhr_count = channels.len();
            for channel in &channels {
                let number = first_string(channel, &["GuideNumber", "channel_number"]);
                if !number.is_empty() {
                    hdhr_numbers.push(number);
                }
            }
        }
        // `array_intersect()` counts the first list's matches, duplicates included
        let in_plex = hdhr_numbers
            .iter()
            .filter(|number| plex_numbers.contains(number))
            .count();
        let mapped = hdhr_numbers
            .iter()
            .filter(|number| lineup_numbers.contains(number))
            .count();
        let missing = hdhr_numbers.len() - mapped;
        if !(in_plex == hdhr_count && missing == 0 && hdhr_count > 0) {
            all_in_sync = false;
        }
        report.total_channels += hdhr_count;
        report.total_in_plex += in_plex;
        report.total_epg_mapped += mapped;
        total_missing += missing;
    }

    let total = report.total_channels;
    (report.status, report.summary) = if total == 0 {
        (
            "warning".into(),
            "No channels found in HDHR lineup. Check your playlist configuration.".into(),
        )
    } else if all_in_sync {
        (
            "ok".into(),
            format!("All {total} channels synchronized and EPG mapped correctly."),
        )
    } else {
        let mut parts = Vec::new();
        if report.total_in_plex < total {
            parts.push(format!("{} channel(s) not yet in Plex", total - report.total_in_plex));
        }
        if total_missing > 0 {
            parts.push(format!("{total_missing} channel(s) missing EPG mapping"));
        }
        (
            "warning".into(),
            format!("{}. Try \"Force Sync Channels\" to fix.", parts.join("; ")),
        )
    };
    Ok(report)
}

/// Writes the DVR and its tuners on the integration.
async fn save_dvr(integration: &Integration, dvr_id: Option<String>, tuners: Option<Value>) -> laravel::Result<()> {
    let stamp = app_time::to_second(app_time::now(&GeneralSettings::load().await?.timezone()));
    update!(Integration::query().filter(Integration::id.eq(integration.id)) {
        plex_dvr_id: dvr_id,
        plex_dvr_tuners: tuners.map(laravel::db::Json),
        updated_at: Some(stamp)
    })
    .await?;
    Ok(())
}

/// The integration's tuners, as a list.
fn tuner_list(integration: &Integration) -> Vec<Value> {
    match integration.plex_dvr_tuners.as_ref().map(|tuners| &tuners.0) {
        Some(Value::Array(tuners)) => tuners.clone(),
        Some(Value::Object(tuners)) => tuners.values().cloned().collect(),
        _ => Vec::new(),
    }
}

/// `addDvrDevice()`: the HDHR endpoint created as a Plex device, attached to the
/// integration's DVR (or a new one on the editor's XMLTV guide), stored as a tuner and its
/// channels synced.
pub async fn add_device(
    integration: &Integration,
    hdhr_base_url: &str,
    epg_url: &str,
    country: &str,
    language: &str,
    playlist_uuid: &str,
    waits: Waits,
) -> Result<String, String> {
    let plex = Plex { integration };
    // The HDHR URL must answer for Plex to take it
    let discover_url = format!("{}/discover.json", hdhr_base_url.trim_end_matches('/'));
    let discover = match tuner_request(client::get(discover_url.clone()), Some(integration.user_id))
        .await
        .timeout(10.seconds())
        .send()
        .await
    {
        Ok(response) if response.successful() => body(&response),
        Ok(response) => {
            return Err(format!(
                "Could not reach HDHR discover.json (HTTP {}) at {discover_url}.",
                response.status().as_u16()
            ));
        }
        Err(client::Error::Status(response)) => {
            return Err(format!(
                "Could not reach HDHR discover.json (HTTP {}) at {discover_url}.",
                response.status().as_u16()
            ));
        }
        Err(error) => return Err(format!("Could not reach HDHR discover.json: {error}")),
    };

    // `tryCreateDevice()`: Plex versions take different requests
    let uri = urlencode(hdhr_base_url);
    let candidates = [
        ("POST", format!("/media/grabbers/devices?uri={uri}")),
        ("PUT", format!("/media/grabbers/devices?uri={uri}")),
        ("POST", format!("/media/grabbers/devices?url={uri}")),
        (
            "POST",
            format!(
                "/media/grabbers/devices?uri={uri}&deviceId={}&deviceAuth={}",
                urlencode(&php_string(discover.get("DeviceID"))),
                urlencode(&php_string(discover.get("DeviceAuth")))
            ),
        ),
    ];
    let mut created = false;
    for (method, path) in candidates {
        if matches!(plex.send(plex.request(method, &path)).await, Ok(response) if response.successful()) {
            created = true;
            break;
        }
    }
    if !created {
        tracing::warn!(
            integration_id = integration.id,
            "PlexManagementService: All device creation attempts failed"
        );
        return Err("Plex rejected the device creation. Ensure the HDHR URL is reachable from Plex and returns valid discover.json/lineup.json.".into());
    }

    let grabbers = match plex.get("/media/grabbers/devices").await {
        Ok(response) if response.successful() => body(&response)
            .pointer("/MediaContainer/Device")
            .cloned()
            .unwrap_or(Value::Null),
        _ => Value::Null,
    };
    let raw_dvrs = plex.dvrs().await.ok().flatten().unwrap_or(Value::Null);
    let devices = flatten_devices(&grabbers, &raw_dvrs);
    let Some(target) = devices
        .iter()
        .find(|device| php_string(device.get("uri")).trim() == hdhr_base_url)
    else {
        return Err("Device was created but could not be found in Plex. Try again or check Plex logs.".into());
    };
    let device_key = php_string(target.get("key"));
    let device_uuid = php_string(target.get("uuid"));
    if !truthy(&device_key) || !truthy(&device_uuid) {
        return Err("Device found but missing key/uuid. Plex may need a restart.".into());
    }
    let parent = php_string(target.get("parentID"));
    let mut dvr_key = Some(parent.clone()).filter(|key| truthy(key));

    if dvr_key.is_none()
        && let Some(stored) = integration.plex_dvr_id.clone().filter(|id| truthy(id))
        && plex.dvr_exists(&stored).await
    {
        dvr_key = Some(stored);
    }
    let owning_dvr = |dvrs: &Value| {
        items(dvrs).into_iter().find_map(|dvr| {
            wrapped(dvr.get("Device").unwrap_or(&Value::Null))
                .into_iter()
                .any(|device| {
                    php_string(device.get("key")) == device_key || php_string(device.get("uuid")) == device_uuid
                })
                .then(|| php_string(dvr.get("key")))
                .filter(|key| truthy(key))
        })
    };
    if dvr_key.is_none() {
        dvr_key = plex.dvrs().await.ok().flatten().and_then(|dvrs| owning_dvr(&dvrs));
    }
    if dvr_key.is_none() {
        let path = format!(
            "/livetv/dvrs?device={}&lineup={}&lineupTitle={}&country={}&language={}",
            urlencode(&device_uuid),
            urlencode(&lineup_id(epg_url)),
            urlencode("m3u-editor XMLTV Guide"),
            urlencode(country),
            urlencode(language)
        );
        let response = plex
            .send(plex.request("POST", &path))
            .await
            .map_err(|error| error.to_string())?;
        if !response.successful() {
            tracing::warn!(
                integration_id = integration.id,
                status = response.status().as_u16(),
                "PlexManagementService: DVR creation failed"
            );
            return Err(format!(
                "Device registered but DVR creation failed (HTTP {}).",
                response.status().as_u16()
            ));
        }
        let fresh = plex.dvrs().await.ok().flatten().unwrap_or(Value::Null);
        dvr_key = owning_dvr(&fresh).or_else(|| {
            items(&fresh)
                .first()
                .map(|dvr| php_string(dvr.get("key")))
                .filter(|key| truthy(key))
        });
    }

    if let Some(dvr_key) = &dvr_key
        && !truthy(&parent)
    {
        let _ = plex
            .send(plex.request("PUT", &format!("/livetv/dvrs/{dvr_key}/devices/{device_key}")))
            .await;
    }

    let mut tuners = tuner_list(integration);
    if let Some(dvr_key) = &dvr_key {
        tuners.push(serde_json::json!({
            "device_key": device_key,
            "playlist_uuid": playlist_uuid,
            "hdhr_base_url": hdhr_base_url,
        }));
        save_dvr(integration, Some(dvr_key.clone()), Some(Value::Array(tuners.clone())))
            .await
            .map_err(|error| error.to_string())?;
    }

    // Plex needs time to fetch and parse the guide before its lineup has channels
    laravel::task::sleep(waits.guide_refresh).await;
    let synced = plex
        .sync_tuner(&device_key, playlist_uuid, &Value::Array(tuners), waits)
        .await;
    let channels = if synced.success {
        format!(" ({} channels mapped)", synced.mapped_channels)
    } else {
        String::new()
    };
    let dvr = dvr_key.map(|key| format!(" (DVR ID: {key})")).unwrap_or_default();
    Ok(format!(
        "HDHR device registered and DVR configured in Plex{dvr}{channels}"
    ))
}

/// `removeDvr()`: the DVR gone from Plex (already gone counts), and forgotten locally.
pub async fn remove_dvr(integration: &Integration, dvr_id: &str) -> Result<String, String> {
    let plex = Plex { integration };
    let response = plex
        .send(plex.request("DELETE", &format!("/livetv/dvrs/{dvr_id}")))
        .await;
    let status = match response {
        Ok(response) => response.status().as_u16(),
        Err(client::Error::Status(response)) => response.status().as_u16(),
        Err(error) => return Err(error.to_string()),
    };
    let deleted = (200..300).contains(&status) || status == 404;
    if deleted && integration.plex_dvr_id.as_deref() == Some(dvr_id) {
        save_dvr(integration, None, None)
            .await
            .map_err(|error| error.to_string())?;
    }
    if deleted {
        Ok("DVR removed from Plex".into())
    } else {
        Err(format!("Failed: {status}"))
    }
}

/// `removeTuner()`: one device off the DVR, the whole DVR with its last one.
pub async fn remove_tuner(integration: &Integration, device_key: &str) -> Result<String, String> {
    let remaining: Vec<Value> = tuner_list(integration)
        .into_iter()
        .filter(|tuner| php_string(tuner.get("device_key")) != device_key)
        .collect();
    let Some(dvr_id) = integration.plex_dvr_id.clone().filter(|id| truthy(id)) else {
        let tuners = (!remaining.is_empty()).then(|| Value::Array(remaining));
        save_dvr(integration, integration.plex_dvr_id.clone(), tuners)
            .await
            .map_err(|error| error.to_string())?;
        return Ok("Tuner reference removed (no DVR registered in Plex).".into());
    };
    if remaining.is_empty() {
        return remove_dvr(integration, &dvr_id).await;
    }
    let plex = Plex { integration };
    let path = format!("/livetv/dvrs/{dvr_id}/devices/{device_key}");
    if let Err(client::Error::Status(response)) = plex.send(plex.request("DELETE", &path)).await
        && response.status().as_u16() != 404
    {
        tracing::warn!(
            integration_id = integration.id,
            device_key,
            status = response.status().as_u16(),
            "PlexManagementService: Device removal returned unexpected status"
        );
    }
    let count = remaining.len();
    save_dvr(integration, Some(dvr_id), Some(Value::Array(remaining)))
        .await
        .map_err(|error| error.to_string())?;
    Ok(format!("Tuner removed. {count} tuner(s) remaining."))
}

/// `defaultDvrSettings()`: Plex's own defaults.
const DEFAULT_DVR_SETTINGS: [(&str, &str); 14] = [
    ("minVideoQuality", "0"),
    ("replaceLowerQuality", "false"),
    ("recordPartials", "true"),
    ("startOffsetMinutes", "0"),
    ("endOffsetMinutes", "0"),
    ("useUmp", "false"),
    ("postprocessingScript", ""),
    ("comskipMethod", "0"),
    ("ButlerTaskRefreshEpgGuides", "true"),
    ("mediaProviderEpgXmltvGuideRefreshStartTime", "10"),
    ("xmltvCustomRefreshInHours", "24"),
    ("kidsCategories", "kids"),
    ("newsCategories", "news"),
    ("sportsCategories", "sports"),
];

/// `refreshGuides()`: the guide's automatic refresh turned on (Plex takes every setting in
/// one request), and a refresh started now.
pub async fn refresh_guides(integration: &Integration) -> Result<String, String> {
    let Some(dvr_id) = integration.plex_dvr_id.clone().filter(|id| truthy(id)) else {
        return Err("No DVR registered. Register a tuner first.".into());
    };
    let plex = Plex { integration };
    // `fetchCurrentDvrSettings()`, in Plex's order
    let mut settings: Vec<(String, String)> = Vec::new();
    if let Ok(response) = plex.get(&format!("/livetv/dvrs/{dvr_id}")).await
        && response.successful()
    {
        let body = body(&response);
        for setting in items(body.pointer("/MediaContainer/Dvr/0/Setting").unwrap_or(&Value::Null)) {
            let value = setting
                .get("value")
                .filter(|value| !value.is_null())
                .or_else(|| setting.get("default").filter(|value| !value.is_null()));
            let id = php_string(setting.get("id"));
            let value = value.map(json::to_string).unwrap_or_default();
            match settings.iter_mut().find(|(key, _)| *key == id) {
                Some(existing) => existing.1 = value,
                None => settings.push((id, value)),
            }
        }
    }
    if settings.is_empty() {
        settings = DEFAULT_DVR_SETTINGS
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
    }
    for (key, value) in [
        ("ButlerTaskRefreshEpgGuides", "true"),
        ("xmltvCustomRefreshInHours", "12"),
    ] {
        match settings.iter_mut().find(|(id, _)| id == key) {
            Some(existing) => existing.1 = value.to_owned(),
            None => settings.push((key.to_owned(), value.to_owned())),
        }
    }
    let query = settings
        .iter()
        .map(|(key, value)| format!("{}={}", urlencode(key), urlencode(value)))
        .collect::<Vec<_>>()
        .join("&");
    let status = match plex
        .send(plex.request("PUT", &format!("/livetv/dvrs/{dvr_id}/prefs?{query}")))
        .await
    {
        Ok(response) => response.status().as_u16(),
        Err(client::Error::Status(response)) => response.status().as_u16(),
        Err(error) => return Err(error.to_string()),
    };
    if !(200..300).contains(&status) {
        return Err(format!("Failed to update DVR preferences: HTTP {status}"));
    }
    let _ = plex.send(plex.request("POST", "/butler/RefreshEPGGuides")).await;
    Ok("EPG guide refresh triggered. Plex will re-fetch the guide data shortly.".into())
}

/// A Plex library (`getAllLibraries()`).
#[derive(Debug, Clone, PartialEq)]
pub struct Library {
    pub key: String,
    pub title: String,
    pub kind: String,
    pub refreshing: bool,
}

/// `getAllLibraries()`: every library, not just movies and shows.
pub async fn libraries(integration: &Integration) -> Result<Vec<Library>, String> {
    let plex = Plex { integration };
    let response = plex.get("/library/sections").await.map_err(|error| error.to_string())?;
    if !response.successful() {
        return Err(format!("Failed to fetch libraries: {}", response.status().as_u16()));
    }
    let body = body(&response);
    Ok(items(body.pointer("/MediaContainer/Directory").unwrap_or(&Value::Null))
        .into_iter()
        .map(|library| Library {
            key: php_string(library.get("key")),
            title: library
                .get("title")
                .filter(|title| !title.is_null())
                .map_or_else(|| "Unknown".to_owned(), json::to_string),
            kind: library
                .get("type")
                .filter(|kind| !kind.is_null())
                .map_or_else(|| "unknown".to_owned(), json::to_string),
            refreshing: library.get("refreshing").is_some_and(json::truthy),
        })
        .collect())
}

/// `scanAllLibraries()`: a scan started on each library.
pub async fn scan_all_libraries(integration: &Integration) -> Result<String, String> {
    let plex = Plex { integration };
    let mut scanned = 0;
    let mut failed = Vec::new();
    for library in libraries(integration).await? {
        let started = matches!(
            plex.get(&format!("/library/sections/{}/refresh", library.key)).await,
            Ok(response) if response.successful()
        );
        if started {
            scanned += 1;
        } else {
            failed.push(library.title);
        }
    }
    let mut message = format!("Scan started for {scanned} libraries");
    if !failed.is_empty() {
        message.push_str(&format!(". Failed: {}", failed.join(", ")));
    }
    if scanned > 0 { Ok(message) } else { Err(message) }
}

/// A DVR recording subscription (`getRecordings()`), created at a Unix time.
#[derive(Debug, Clone, PartialEq)]
pub struct Recording {
    pub title: String,
    pub kind: String,
    pub created_at: Option<i64>,
}

/// `getRecordings()`.
pub async fn recordings(integration: &Integration) -> Result<Vec<Recording>, String> {
    let plex = Plex { integration };
    let response = plex
        .get("/media/subscriptions")
        .await
        .map_err(|error| error.to_string())?;
    if !response.successful() {
        return Err(format!("Failed to fetch recordings: {}", response.status().as_u16()));
    }
    let body = body(&response);
    Ok(items(
        body.pointer("/MediaContainer/MediaSubscription")
            .unwrap_or(&Value::Null),
    )
    .into_iter()
    .map(|recording| Recording {
        title: recording
            .get("title")
            .filter(|title| !title.is_null())
            .map_or_else(|| "Unknown".to_owned(), json::to_string),
        kind: recording
            .get("type")
            .filter(|kind| !kind.is_null())
            .map_or_else(|| "unknown".to_owned(), json::to_string),
        created_at: recording.get("createdAt").and_then(Value::as_i64),
    })
    .collect())
}
