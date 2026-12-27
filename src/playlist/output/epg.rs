//! A playlist's XMLTV guide (`EpgGenerateController::generate()`): a `<channel>` per output
//! channel (once per tvg-id), then the mapped EPGs' cached programmes, the dummy programmes
//! and the network schedules.
//!
//! A channel with an AED profile gets its event's programmes (`AedExtractorService`), and an
//! EPG without a usable programme cache is read from its source XMLTV file instead.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use futures_util::StreamExt;
use laravel::db::{self, col};
use laravel::str::Uuid;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use laravel::time::{Span, Timestamp, ZonedDateTime};
use serde_json::Value;
use tokio::sync::mpsc;

use super::channels::{self, OutputChannel, Vod};
use super::m3u::{self, Environment, php_truthy};
use super::numbering::{Number, Sequence};
use super::xmltv_file::{self, EpgFile};
use super::{DummyEpg, Playlist};
use crate::epg::aed::{AedProfile, Extractor, post_event_title, pre_event_title};
use crate::epg::artwork;
use crate::epg::store::{self, CachedEpg, Store, StoredProgramme};
use crate::models::{Network, NetworkProgramme};
use crate::support::app_time;
use crate::support::{json, numbers, strings, xml};

/// A channel's place under a mapped EPG channel.
#[derive(Debug, Clone)]
pub(super) struct Mapped {
    pub(super) tvg_id: String,
    pub(super) tvg_shift: i64,
}

/// A channel that gets dummy programmes, or its AED profile's event.
#[derive(Debug)]
struct DummyChannel {
    tvg_id: String,
    title: String,
    group: String,
    /// `title_custom ?? title`, which the AED profile reads its event from.
    raw_title: String,
    aed_profile_id: Option<i64>,
}

/// An EPG the guide reads programmes from, with its store open.
struct MappedEpg {
    is_schedules_direct: bool,
    uuid: String,
    source: Source,
    /// Its channels' mappings, keyed by EPG channel id, each list in channel order.
    mappings: HashMap<String, Vec<Mapped>>,
    channel_ids: Vec<String>,
}

/// Where an EPG's programmes come from.
enum Source {
    /// Its programme cache.
    Store(Store),
    /// Its XMLTV file, without a usable cache (`processEpgWithXmlReader()`).
    File(PathBuf),
    /// Neither.
    Nothing,
}

/// Everything decided before the first byte goes out.
pub struct Prepared {
    environment: Environment,
    timezone: TimeZone,
    now: Timestamp,
    logo_proxy: bool,
    dummy: DummyEpg,
    channels_xml: String,
    epgs: Vec<MappedEpg>,
    dummy_channels: Vec<DummyChannel>,
    /// The dummy channels' AED profiles.
    aed_profiles: Vec<AedProfile>,
    /// Network id to its channel's tvg-id, in first-seen order.
    networks: Vec<(i64, String)>,
}

/// Builds the `<channel>` section and works out where the programmes come from.
pub async fn prepare(playlist: &Playlist, environment: Environment, disk: &Path) -> laravel::Result<Box<Prepared>> {
    let timezone = environment.settings.timezone();
    let now = app_time::instant();
    let override_profiles: HashSet<i64> = db::table("aed_profiles")
        .filter(col("override").eq(true) & col("user_id").eq(playlist.user_id))
        .pluck::<i64>("id")
        .await?
        .into_iter()
        .collect();

    let mut sequence = Sequence::new(&playlist.numbering);
    let tvg_pattern = m3u::tvg_id_pattern();
    let custom = channels::is_custom_context(playlist);
    let placeholder = format!("{}/placeholder.png", environment.root_url);
    let logo_proxy = playlist.enable_logo_proxy;
    let mut emitted: HashSet<String> = HashSet::new();
    let mut channels_xml = String::new();
    // EPG id to (EPG channel id, mapping) in channel order, EPGs in first-seen order
    let mut epg_channels: Vec<(i64, Vec<(String, Mapped)>)> = Vec::new();
    let mut dummy_channels: Vec<DummyChannel> = Vec::new();
    let mut aed_profiles: HashSet<i64> = HashSet::new();
    let mut networks: Vec<(i64, String)> = Vec::new();

    let mut rows = channels::stream(playlist, Vod::PerPlaylist).await?;
    while let Some(channel) = rows.next().await {
        let channel = channel?;
        if let Some(network_id) = channel.network_id.filter(|id| *id != 0) {
            let tvg_id = channel
                .stream_id
                .clone()
                .unwrap_or_else(|| format!("network-{network_id}"));
            match networks.iter_mut().find(|(id, _)| *id == network_id) {
                Some(entry) => entry.1 = tvg_id,
                None => networks.push((network_id, tvg_id)),
            }
        }

        let number = sequence.next(m3u::own_number(&channel, custom));
        let mut tvg_id = m3u::tvg_id(&channel, playlist.numbering.id_channel_by, number.as_ref());
        if let Some(pattern) = &tvg_pattern
            && let Some(cleaned) = pattern.replace_all(&tvg_id, "")
        {
            tvg_id = cleaned;
        }
        if emitted.contains(&tvg_id) {
            continue;
        }

        let raw_title = channel.title_custom.clone().or_else(|| channel.title.clone());
        let title = xml::escape(raw_title.as_deref().unwrap_or_default());
        let aed_profile = channel
            .aed_profile_id
            .or(channel.group_aed_profile_id)
            .filter(|id| *id != 0);
        let aed_override = aed_profile.is_some_and(|id| override_profiles.contains(&id));

        if let Some(epg_id) = channel.epg_id
            && !aed_override
        {
            emitted.insert(tvg_id.clone());
            let mapped = Mapped {
                tvg_id: tvg_id.clone(),
                tvg_shift: channel.tvg_shift.as_deref().map_or(0, numbers::int),
            };
            let key = channel.epg_channel_key.clone().unwrap_or_default();
            match epg_channels.iter_mut().find(|(id, _)| *id == epg_id) {
                Some((_, list)) => list.push((key, mapped)),
                None => epg_channels.push((epg_id, vec![(key, mapped)])),
            }

            let mut icon = mapped_icon(&channel);
            if !php_truthy(&icon) {
                icon = placeholder.clone();
            }
            if logo_proxy {
                icon = environment.logo_proxy_url(&icon);
            }

            channels_xml.push_str(&format!("  <channel id=\"{tvg_id}\">\n"));
            channels_xml.push_str(&format!(
                "    <display-name lang=\"{}\">{title}</display-name>",
                channel.epg_lang.as_deref().unwrap_or_default()
            ));
            if let Some(number) = &number {
                channels_xml.push_str(&format!("    <display-name>{number}</display-name>"));
            }
            if php_truthy(&icon) {
                channels_xml.push_str(&format!("\n    <icon src=\"{}\"/>", xml::escape(&icon)));
            }
            channels_xml.push_str("\n  </channel>\n");
        } else if playlist.dummy_epg.enabled || aed_profile.is_some() {
            emitted.insert(tvg_id.clone());
            if let Some(profile) = aed_profile {
                aed_profiles.insert(profile);
            }

            let mut icon = channel
                .logo
                .clone()
                .or_else(|| channel.logo_internal.clone())
                .unwrap_or_default();
            if !php_truthy(&icon) {
                icon = placeholder.clone();
            }
            if logo_proxy {
                icon = environment.logo_proxy_url(&icon);
            }
            let icon = xml::escape(&icon);

            let dummy_title = xml::escape(
                &dummy_title(&channel, &playlist.dummy_epg, number.as_ref())
                    .or_else(|| raw_title.clone())
                    .unwrap_or_default(),
            );
            dummy_channels.push(DummyChannel {
                tvg_id: tvg_id.clone(),
                title: dummy_title.clone(),
                group: channel
                    .group
                    .clone()
                    .or_else(|| channel.group_internal.clone())
                    .unwrap_or_default(),
                raw_title: raw_title.clone().unwrap_or_default(),
                aed_profile_id: aed_profile,
            });

            channels_xml.push_str(&format!(
                "  <channel id=\"{tvg_id}\">\n    <display-name>{dummy_title}</display-name>"
            ));
            if let Some(number) = &number {
                channels_xml.push_str(&format!("\n    <display-name>{number}</display-name>"));
            }
            if php_truthy(&icon) {
                channels_xml.push_str(&format!("\n    <icon src=\"{icon}\"/>"));
            }
            channels_xml.push_str("\n  </channel>\n");
        }
    }

    let aed_profiles = if aed_profiles.is_empty() {
        Vec::new()
    } else {
        AedProfile::find_many(aed_profiles.into_iter().collect(), None).await?
    };

    // The EPGs (in the database's order), each with a usable programme store
    let mut epgs = Vec::new();
    if !epg_channels.is_empty() {
        let ids: Vec<i64> = epg_channels.iter().map(|(id, _)| *id).collect();
        // Not the `Epg` model: the import saves that whole, and these columns are the editor's
        type Row = (
            i64,
            Uuid,
            Option<bool>,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            i64,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<(i64, CachedEpg, bool, Option<String>, EpgFile)> = db::table("epgs")
            .select([
                "id",
                "uuid",
                "is_cached",
                "processing_phase",
                "status",
                "source_type",
                "name",
                "user_id",
                "url",
                "uploads",
            ])
            .filter(col("id").is_in(ids))
            .get::<Row>()
            .await?
            .into_iter()
            .map(
                |(id, uuid, is_cached, processing_phase, status, source_type, name, user_id, url, uploads)| {
                    let epg = CachedEpg {
                        uuid: Some(uuid.to_string()),
                        processing_phase,
                        status,
                    };
                    let file = EpgFile {
                        name,
                        user_id,
                        url,
                        uploads,
                        // `Epg::getFilePathAttribute()`
                        file_path: Some(format!("epg/{uuid}/epg.xml")),
                        is_schedules_direct: source_type.as_deref() == Some("schedules_direct"),
                    };
                    (id, epg, is_cached.unwrap_or(false), source_type, file)
                },
            )
            .collect();

        for (id, epg, is_cached, source_type, file) in rows {
            let Some((_, list)) = epg_channels.iter().find(|(epg_id, _)| *epg_id == id) else {
                continue;
            };
            let uuid = epg.uuid.clone().unwrap_or_default();
            let store = (is_cached && store::is_valid(disk, &epg))
                .then(|| Store::open(disk, &uuid))
                .flatten();
            let source = match store {
                Some(store) => Source::Store(store),
                None => match xmltv_file::locate(&file, &playlist.name, disk).await? {
                    Some(path) => Source::File(path),
                    None => Source::Nothing,
                },
            };
            let mut mappings: HashMap<String, Vec<Mapped>> = HashMap::new();
            let mut channel_ids = Vec::new();
            for (key, mapped) in list {
                if !mappings.contains_key(key) {
                    channel_ids.push(key.clone());
                }
                mappings.entry(key.clone()).or_default().push(mapped.clone());
            }
            epgs.push(MappedEpg {
                is_schedules_direct: source_type.as_deref() == Some("schedules_direct"),
                uuid,
                source,
                mappings,
                channel_ids,
            });
        }
    }

    Ok(Box::new(Prepared {
        environment,
        timezone,
        now,
        logo_proxy,
        dummy: playlist.dummy_epg.clone(),
        channels_xml,
        epgs,
        dummy_channels,
        aed_profiles,
        networks,
    }))
}

/// The `<channel>` icon of a mapped channel: its logo override, else the EPG's or its own.
fn mapped_icon(channel: &OutputChannel) -> String {
    if let Some(logo) = channel.logo.as_deref().filter(|logo| php_truthy(logo)) {
        return logo.to_owned();
    }
    match channel.logo_type.as_deref() {
        Some("epg") => channel.epg_icon.clone().unwrap_or_default(),
        Some("channel") => channel
            .logo
            .clone()
            .or_else(|| channel.logo_internal.clone())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// The dummy display title from the fallback order: the first non-empty value, else the last
/// one tried (`null` when none was, or a method isn't known).
pub fn dummy_title(channel: &OutputChannel, dummy: &DummyEpg, number: Option<&Number>) -> Option<String> {
    let mut title = None;
    for method in &dummy.fallback_order {
        title = match method.as_str() {
            Some("title") => channel.title_custom.clone().or_else(|| channel.title.clone()),
            Some("name") => channel.name_custom.clone().or_else(|| channel.name.clone()),
            Some("stream_id") => channel
                .stream_id_custom
                .clone()
                .or_else(|| channel.stream_id.clone())
                .or_else(|| channel.source_id.clone()),
            Some("number") => Some(
                number
                    .filter(|number| number.is_truthy())
                    .map(ToString::to_string)
                    .unwrap_or_default(),
            ),
            _ => None,
        };
        if title.as_deref().is_some_and(php_truthy) {
            break;
        }
    }
    title
}

/// Sends the guide in chunks.
pub async fn write(prepared: Prepared, sender: mpsc::Sender<String>) -> laravel::Result<()> {
    let Prepared {
        environment,
        timezone,
        now,
        logo_proxy,
        dummy,
        channels_xml,
        epgs,
        dummy_channels,
        aed_profiles,
        networks,
    } = prepared;
    let send = |chunk: String| {
        let sender = sender.clone();
        async move {
            sender
                .send(chunk)
                .await
                .map_err(|_| laravel::Error::msg("the EPG response closed"))
        }
    };

    send(format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\" ?><!DOCTYPE tv SYSTEM \"xmltv.dtd\">\n<tv generator-info-name=\"Generated by m3u editor\" generator-info-url=\"{}\">\n",
        environment.root_url
    ))
    .await?;
    send(channels_xml).await?;

    // The cached programmes, read on a blocking thread
    let window = date_window(now, &timezone);
    for epg in epgs {
        let sender = sender.clone();
        let environment = environment.clone();
        let window = window.clone();
        let timezone = timezone.clone();
        laravel::task::spawn_blocking(move || {
            programmes(&epg, &window, &environment, logo_proxy, &timezone, |chunk| {
                sender
                    .blocking_send(chunk)
                    .map_err(|_| laravel::Error::msg("the EPG response closed"))
            })
        })
        .await
        .map_err(|error| laravel::Error::msg(error.to_string()))??;
    }

    if !dummy_channels.is_empty() {
        let slots = dummy_slots(&dummy, now, &timezone)?;
        let extractor = (!aed_profiles.is_empty()).then(|| {
            Extractor::new(now).with_sports(crate::sports::aed::SportsAed::new(
                &environment.settings,
                now,
                timezone.clone(),
                environment.clone(),
            ))
        });
        for channel in &dummy_channels {
            let tvg_id = xml::escape(&channel.tvg_id);
            let group = xml::escape(&channel.group);
            let profile = channel
                .aed_profile_id
                .and_then(|id| aed_profiles.iter().find(|profile| profile.id == id));
            if let (Some(profile), Some(extractor)) = (profile, extractor.as_ref()) {
                let aed = AedChannel {
                    tvg_id: &tvg_id,
                    group: dummy.category.then_some(group.as_str()),
                    raw_title: &channel.raw_title,
                    days: profile.dummy_epg_days.map_or(dummy.days, i64::from),
                };
                if let Some(buffer) = aed.programmes(profile, extractor, now, &timezone).await? {
                    send(buffer).await?;
                }
                continue;
            }
            let mut buffer = String::new();
            for (start, stop) in &slots {
                buffer.push_str(&format!(
                    "  <programme channel=\"{tvg_id}\" start=\"{start}\" stop=\"{stop}\">\n    <title>{title}</title>\n    <desc>{title}</desc>\n",
                    title = channel.title
                ));
                if dummy.category {
                    buffer.push_str(&format!("    <category lang=\"en\">{group}</category>\n"));
                }
                buffer.push_str("  </programme>\n");
            }
            send(buffer).await?;
        }
    }

    if !networks.is_empty() {
        send(network_programmes(&networks, now, &timezone).await?).await?;
    }

    send("</tv>".into()).await
}

/// The local dates the cached programmes are read for: a day back to `DEFAULT_EPG_DAYS`
/// ahead.
fn date_window(now: Timestamp, timezone: &TimeZone) -> Vec<String> {
    let days = crate::config::editor()
        .default_epg_days
        .and_then(|value| numbers::numeric(&value))
        .filter(|days| *days > 0.0)
        .map_or(7, |days| days as i64);
    let today = now.to_zoned_datetime(timezone.clone()).date();
    let (Ok(first), Ok(last)) = (
        today.checked_sub(laravel::time::Span::new().days(1)),
        today.checked_add(laravel::time::Span::new().days(days)),
    ) else {
        return Vec::new();
    };
    let mut dates = Vec::new();
    let mut date = first;
    while date <= last {
        dates.push(date.strftime("%Y-%m-%d").to_string());
        let Ok(next) = date.tomorrow() else { break };
        date = next;
    }
    dates
}

/// An EPG's `<programme>`s from its store, for each channel mapped to them.
fn programmes(
    epg: &MappedEpg,
    dates: &[String],
    environment: &Environment,
    logo_proxy: bool,
    timezone: &TimeZone,
    mut send: impl FnMut(String) -> laravel::Result<()>,
) -> laravel::Result<()> {
    let store = match &epg.source {
        Source::Store(store) => store,
        Source::File(path) => return xmltv_file::programmes(path, &epg.mappings, timezone, send),
        Source::Nothing => return Ok(()),
    };
    let order = store
        .channel_order(dates, &epg.channel_ids)
        .map_err(|error| laravel::Error::msg(error.to_string()))?;
    for channel_id in order {
        let Some(mappings) = epg.mappings.get(&channel_id) else {
            continue;
        };
        let rows = store
            .programmes(&channel_id, dates)
            .map_err(|error| laravel::Error::msg(error.to_string()))?;
        let mut buffer = String::new();
        for row in &rows {
            let artwork = artwork_xml(row, epg, environment, logo_proxy);
            for mapped in mappings {
                buffer.push_str(&programme_xml(row, mapped, &artwork));
            }
            if buffer.len() > 65_536 {
                send(std::mem::take(&mut buffer))?;
            }
        }
        if !buffer.is_empty() {
            send(buffer)?;
        }
    }
    Ok(())
}

/// One cached programme for one mapped channel.
fn programme_xml(row: &StoredProgramme, mapped: &Mapped, artwork: &(String, String)) -> String {
    let data = &row.data;
    let field = |key: &str| data.get(key).filter(|value| json::truthy(value)).map(json::to_string);

    // The cache's times are UTC; a programme with no stop has none, shifted or not
    let utc = |ts: i64| format_time(ts + mapped.tvg_shift * 3600, &TimeZone::UTC);
    let start = utc(row.start_ts);
    let stop = row.stop_ts.map(utc);

    let mut xml = format!(
        "  <programme channel=\"{}\" start=\"{start}\"",
        xml::escape(&mapped.tvg_id)
    );
    if let Some(stop) = stop {
        xml.push_str(&format!(" stop=\"{stop}\""));
    }
    xml.push_str(">\n");
    for (key, element) in [
        ("title", "title"),
        ("subtitle", "sub-title"),
        ("desc", "desc"),
        ("category", "category"),
    ] {
        if let Some(value) = field(key) {
            xml.push_str(&format!("    <{element}>{}</{element}>\n", xml::escape(&value)));
        }
    }
    xml.push_str(&artwork.0);
    for (system, value) in episode_numbers(data.get("episode_nums")) {
        let system = system
            .filter(|system| !system.is_empty())
            .map(|system| format!(" system=\"{}\"", xml::escape(&system)))
            .unwrap_or_default();
        xml.push_str(&format!(
            "    <episode-num{system}>{}</episode-num>\n",
            xml::escape(&value)
        ));
    }
    if data.get("new").is_some_and(json::truthy) {
        xml.push_str("    <new />\n");
    }
    if let Some(rating) = field("rating") {
        xml.push_str(&format!(
            "    <rating><value>{}</value></rating>\n",
            xml::escape(&rating)
        ));
    }
    xml.push_str(&artwork.1);
    xml.push_str("  </programme>\n");
    xml
}

/// `EpisodeNumberNormalizer::forProgramme()` of a cached programme (`episode_nums` is always
/// there once hydrated).
fn episode_numbers(numbers: Option<&Value>) -> Vec<(Option<String>, String)> {
    let entries = match numbers {
        None => return Vec::new(),
        Some(Value::Array(_) | Value::Object(_)) => artwork::values(numbers),
        Some(_) => return Vec::new(),
    };
    entries
        .into_iter()
        .filter(|entry| entry.is_object())
        .filter_map(|entry| {
            let system = match entry.get("system") {
                None | Some(Value::Null) => None,
                Some(Value::String(system)) => Some(system.as_str()),
                Some(_) => return None,
            };
            let value = artwork::text(entry, "value");
            crate::epg::cache::episode::normalize(system, &value).map(|number| (number.system, number.value))
        })
        .collect()
}

/// `programmeArtworkXml()`: the `<icon>` list and the role `<image>` list.
fn artwork_xml(
    row: &StoredProgramme,
    epg: &MappedEpg,
    environment: &Environment,
    logo_proxy: bool,
) -> (String, String) {
    let data = &row.data;
    let images = artwork::values(data.get("images"));
    let image_url = |url: &str| -> String {
        if logo_proxy && !schedules_direct_image(url, epg) {
            environment.logo_proxy_url(url)
        } else {
            url.to_owned()
        }
    };

    let mut icons = String::new();
    let raw_icon = data.get("icon");
    let primary = strings::trim(&raw_icon.map(json::to_string).unwrap_or_default()).to_owned();
    let geometry = if primary.is_empty() {
        None
    } else {
        artwork::url_geometry(&images, &primary)
    };
    if raw_icon.is_some_and(json::truthy) {
        let dimensions = match geometry {
            Some((width, height)) if (width, height) != (0, 0) => format!(" width=\"{width}\" height=\"{height}\""),
            _ => String::new(),
        };
        let icon = raw_icon.map(json::to_string).unwrap_or_default();
        icons.push_str(&format!(
            "    <icon src=\"{}\"{dimensions}/>\n",
            xml::escape(&image_url(&icon))
        ));
    }
    for image in &images {
        let url = artwork::text(image, "url");
        if url.is_empty() || (geometry.is_some() && url == primary) {
            continue;
        }
        let width = image.get("width").map_or(0, json::int);
        let height = image.get("height").map_or(0, json::int);
        let dimensions = if width > 0 && height > 0 {
            format!(" width=\"{width}\" height=\"{height}\"")
        } else {
            String::new()
        };
        icons.push_str(&format!(
            "    <icon src=\"{}\"{dimensions}/>\n",
            xml::escape(&image_url(&url))
        ));
    }

    // `programmeRoleImages()`: the poster, the backdrop, then any still or cast art, each URL
    // and role once
    let mut roles: Vec<(String, String, Option<i64>, Option<String>)> = Vec::new();
    let mut add = |image: Option<&Value>, role: String| {
        let Some(image) = image else { return };
        let url = artwork::text(image, "url");
        if url.is_empty() || roles.iter().any(|(seen, kind, _, _)| *seen == url && *kind == role) {
            return;
        }
        roles.push((url, role, artwork::size(image), artwork::orientation(image)));
    };
    add(artwork::poster(&images, raw_icon), "poster".into());
    add(artwork::backdrop(&images), "backdrop".into());
    for image in &images {
        let kind = artwork::kind(image);
        if image.is_object() && matches!(kind.as_str(), "still" | "person" | "character") {
            add(Some(image), kind);
        }
    }
    let mut role_images = String::new();
    for (url, role, size, orient) in roles {
        let mut attributes = format!(" type=\"{role}\"");
        if let Some(size) = size {
            attributes.push_str(&format!(" size=\"{size}\""));
        }
        if let Some(orient) = orient {
            attributes.push_str(&format!(" orient=\"{orient}\""));
        }
        role_images.push_str(&format!(
            "    <image{attributes}>{}</image>\n",
            xml::escape(&image_url(&url))
        ));
    }
    (icons, role_images)
}

/// `isSchedulesDirectImageUrl()`: this EPG's own Schedules Direct image route, matched on the
/// path (`/schedules-direct/{uuid}/image/{file}`), with at most a `?v=` version query.
fn schedules_direct_image(url: &str, epg: &MappedEpg) -> bool {
    if !epg.is_schedules_direct || url.contains('#') {
        return false;
    }
    let (rest, query) = match url.split_once('?') {
        Some((rest, query)) => (rest, Some(query)),
        None => (url, None),
    };
    if query.is_some_and(|query| {
        !query
            .strip_prefix("v=")
            .is_some_and(|version| !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit()))
    }) {
        return false;
    }
    let path = match rest.split_once("://") {
        Some((_, after)) => {
            let authority_end = after.find('/').unwrap_or(after.len());
            if after[..authority_end].contains('@') {
                return false;
            }
            &after[authority_end..]
        }
        None => rest,
    };
    let prefix = format!("/schedules-direct/{}/image/", epg.uuid);
    let Some(position) = path.rfind(&prefix) else {
        return false;
    };
    let file = &path[position + prefix.len()..];
    !file.is_empty()
        && file
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        && file != "."
        && file != ".."
}

/// The standard dummy programme slots, from the start of today for the configured days.
fn dummy_slots(dummy: &DummyEpg, now: Timestamp, timezone: &TimeZone) -> laravel::Result<Vec<(String, String)>> {
    if dummy.length == 0 {
        return Err(laravel::Error::msg("Division by zero"));
    }
    let midnight = now
        .to_zoned_datetime(timezone.clone())
        .start_of_day()
        .map_err(|error| laravel::Error::msg(error.to_string()))?
        .timestamp();
    let iterations = ((dummy.days * 24 * 60) as f64 / dummy.length as f64) as i64;
    let length = dummy.length * 60;
    Ok((0..iterations.max(0))
        .map(|index| {
            let start = midnight.as_second() + index * length;
            (format_time(start, timezone), format_time(start + length, timezone))
        })
        .collect())
}

/// A dummy channel whose AED profile names its event.
struct AedChannel<'a> {
    /// Escaped.
    tvg_id: &'a str,
    /// The escaped group, when the playlist puts it in the category.
    group: Option<&'a str>,
    raw_title: &'a str,
    days: i64,
}

impl AedChannel<'_> {
    /// The AED path of `EpgGenerateController`'s dummy programmes: padding, the event and its
    /// aftermath when the title gives a time, else the event in event-long slots. `None` when
    /// the profile resolves no event.
    async fn programmes(
        &self,
        profile: &AedProfile,
        extractor: &Extractor,
        now: Timestamp,
        timezone: &TimeZone,
    ) -> laravel::Result<Option<String>> {
        let Some(event) = extractor.resolve(profile, self.raw_title, self.days).await? else {
            return Ok(None);
        };
        let icon = event
            .icon
            .clone()
            .or_else(|| profile.logo_url.clone())
            .filter(|url| php_truthy(url))
            .map(|url| xml::escape(&url));
        let category = event
            .category
            .clone()
            .or_else(|| profile.category.clone())
            .filter(|name| php_truthy(name))
            .map(|name| xml::escape(&name))
            .or_else(|| self.group.map(str::to_owned));
        let title = xml::escape(&event.title);
        let desc = event
            .description
            .as_deref()
            .filter(|desc| php_truthy(desc))
            .map_or_else(|| title.clone(), xml::escape);
        let slot = Span::new().minutes(i64::from(profile.event_duration_minutes));
        let error = |error: laravel::time::Error| laravel::Error::msg(error.to_string());
        let add = |at: &ZonedDateTime| at.checked_add(slot).map_err(error);
        let window_start = now.to_zoned_datetime(timezone.clone()).start_of_day().map_err(error)?;

        let mut buffer = String::new();
        let mut emit = |title: &str, desc: &str, start: &ZonedDateTime, stop: &ZonedDateTime| {
            buffer.push_str(&format!(
                "  <programme channel=\"{}\" start=\"{}\" stop=\"{}\">\n    <title>{title}</title>\n",
                self.tvg_id,
                start.strftime("%Y%m%d%H%M%S %z"),
                stop.strftime("%Y%m%d%H%M%S %z"),
            ));
            if let Some(icon) = &icon {
                buffer.push_str(&format!("    <icon src=\"{icon}\"/>\n"));
            }
            buffer.push_str(&format!("    <desc>{desc}</desc>\n"));
            if let Some(category) = &category {
                buffer.push_str(&format!("    <category lang=\"en\">{category}</category>\n"));
            }
            buffer.push_str("  </programme>\n");
        };

        let (Some(start), Some(end)) = (event.start.clone().filter(|_| event.has_time()), event.end.clone()) else {
            if profile.event_duration_minutes == 0 {
                return Err(laravel::Error::msg("Division by zero"));
            }
            let iterations = ((self.days * 24 * 60) as f64 / f64::from(profile.event_duration_minutes)) as i64;
            let mut cursor = window_start;
            for _ in 0..iterations.max(0) {
                let slot_end = add(&cursor)?;
                emit(&title, &desc, &cursor, &slot_end);
                cursor = slot_end;
            }
            return Ok(Some(buffer));
        };

        let window_end = window_start.checked_add(Span::new().days(self.days)).map_err(error)?;
        // Padding up to the event, capped at the window's end so a far-off event can't make
        // months of it
        let pre_event_end = if start < window_end {
            start.clone()
        } else {
            window_end.clone()
        };
        let mut cursor = window_start;
        while cursor < pre_event_end {
            let slot_end = add(&cursor)?.min(pre_event_end.clone());
            if let Some(pre_title) = pre_event_title(profile, self.raw_title, &event, &cursor) {
                let pre_title = xml::escape(&pre_title);
                emit(&pre_title, &pre_title, &cursor, &slot_end);
            }
            cursor = slot_end;
        }
        if start < window_end {
            emit(&title, &desc, &start, &end);
        }
        if let Some(post_title) = post_event_title(profile, self.raw_title, &event) {
            let post_title = xml::escape(&post_title);
            let mut cursor = end;
            while cursor < window_end {
                let slot_end = add(&cursor)?.min(window_end.clone());
                emit(&post_title, &post_title, &cursor, &slot_end);
                cursor = slot_end;
            }
        }
        Ok(Some(buffer))
    }
}

/// `format('YmdHis O')` of an instant in a timezone.
fn format_time(seconds: i64, timezone: &TimeZone) -> String {
    Timestamp::from_second(seconds)
        .map(|at| {
            at.to_zoned_datetime(timezone.clone())
                .strftime("%Y%m%d%H%M%S %z")
                .to_string()
        })
        .unwrap_or_default()
}

/// The schedules of the guide's network channels, from a day ago on.
async fn network_programmes(
    networks: &[(i64, String)],
    now: Timestamp,
    timezone: &TimeZone,
) -> laravel::Result<String> {
    let ids: Vec<i64> = networks.iter().map(|(id, _)| *id).collect();
    let since = since_day_before(now, timezone)?;
    let found = Network::query().filter(Network::id.is_in(ids.clone())).get().await?;
    let programmes = NetworkProgramme::query()
        .filter(NetworkProgramme::network_id.is_in(ids) & NetworkProgramme::end_time.gt(since))
        .order_by(NetworkProgramme::start_time.asc())
        .get()
        .await?;

    let mut xml = String::new();
    for network in found {
        let Some((_, tvg_id)) = networks.iter().find(|(id, _)| *id == network.id) else {
            continue;
        };
        for programme in programmes.iter().filter(|programme| programme.network_id == network.id) {
            let start = local(programme.start_time, timezone);
            let stop = local(programme.end_time, timezone);
            xml.push_str(&format!(
                "  <programme channel=\"{}\" start=\"{start}\" stop=\"{stop}\">\n    <title>{}</title>\n",
                xml::escape(tvg_id),
                xml::escape(&programme.title)
            ));
            let description = programme.description.as_deref().map(xml::escape).unwrap_or_default();
            if php_truthy(&description) {
                xml.push_str(&format!("    <desc>{description}</desc>\n"));
            }
            let image = programme.image.as_deref().map(xml::escape).unwrap_or_default();
            if php_truthy(&image) {
                xml.push_str(&format!("    <icon src=\"{image}\"/>\n"));
            }
            let category = if programme.contentable_type == "App\\Models\\Episode" {
                "Series"
            } else {
                "Movie"
            };
            xml.push_str(&format!("    <category>{category}</category>\n  </programme>\n"));
        }
    }
    Ok(xml)
}

/// `now()->subDay()` as the wall-clock time a `timestamp without time zone` column compares
/// with.
pub(crate) fn yesterday(timezone: &TimeZone) -> laravel::Result<DateTime> {
    since_day_before(app_time::instant(), timezone)
}

fn since_day_before(now: Timestamp, timezone: &TimeZone) -> laravel::Result<DateTime> {
    civil(now, timezone)
        .checked_sub(laravel::time::Span::new().days(1))
        .map_err(|error| laravel::Error::msg(error.to_string()))
}

/// The wall-clock time a `timestamp without time zone` column compares with.
fn civil(at: Timestamp, timezone: &TimeZone) -> DateTime {
    let local = at.to_zoned_datetime(timezone.clone()).datetime();
    local.with().subsec_nanosecond(0).build().unwrap_or(local)
}

/// A stored wall-clock time, formatted with its offset in the app timezone.
pub(crate) fn local(at: DateTime, timezone: &TimeZone) -> String {
    at.to_zoned_datetime(timezone.clone())
        .map(|zoned: ZonedDateTime| zoned.strftime("%Y%m%d%H%M%S %z").to_string())
        .unwrap_or_default()
}

/// Part of every cached guide's file name, so a guide cached by another version (the PHP app's,
/// still fresh by its modified time after an upgrade, #1907) is never served. Change it when the
/// guide's output changes; `app:cleanup-stale-files` deletes the files without it at boot.
pub const CACHE_VERSION: &str = "v2";

/// The cached guide's path on the `local` disk (`EpgCacheService::getPlaylistEpgCachePath()`).
pub fn cache_path(playlist: &Playlist, compressed: bool) -> String {
    let table = match playlist.kind {
        super::Kind::Standard => "playlists",
        super::Kind::Custom => "custom_playlists",
        super::Kind::Merged => "merged_playlists",
        super::Kind::Alias => "playlist_aliases",
    };
    cache_file(table, playlist.id, compressed)
}

fn cache_file(table: &str, id: i64, compressed: bool) -> String {
    let extension = if compressed { "xml.gz" } else { "xml" };
    format!("playlist-epg-files/{table}-{id}-epg.{CACHE_VERSION}.{extension}")
}

/// Whether a file in `playlist-epg-files` is a guide this version caches and serves.
pub fn is_current_cache_file(name: &str) -> bool {
    [".xml", ".xml.gz"]
        .iter()
        .any(|extension| name.ends_with(&format!("-epg.{CACHE_VERSION}{extension}")))
}

/// `EpgCacheService::clearForChannelIds()`: deletes the cached EPG files of every playlist that
/// outputs these channels: their source playlists, the custom playlists they're in, the merged
/// playlists of those sources, and the aliases of either, so the next request rebuilds them.
pub async fn clear_cache_for_channel_ids(channel_ids: &[i64]) -> laravel::Result<()> {
    if channel_ids.is_empty() {
        return Ok(());
    }
    // A chunk at a time: a Select all can pass a whole provider's channels
    let mut sources: Vec<i64> = Vec::new();
    let mut customs: Vec<i64> = Vec::new();
    for chunk in channel_ids.chunks(crate::playlist::channels::UPDATE_BATCH) {
        sources.extend(
            db::table("channels")
                .filter(col("id").is_in(chunk.iter().copied()) & col("playlist_id").is_not_null())
                .distinct()
                .pluck::<i64>("playlist_id")
                .await?,
        );
        customs.extend(
            db::table("channel_custom_playlist")
                .filter(col("channel_id").is_in(chunk.iter().copied()))
                .distinct()
                .pluck::<i64>("custom_playlist_id")
                .await?,
        );
    }
    sources.sort_unstable();
    sources.dedup();
    customs.sort_unstable();
    customs.dedup();
    clear_with_dependents(&sources, &customs).await
}

/// `EpgCacheService::clearForGroup()`: the cached EPG files of the group's playlist and the
/// custom playlists holding its channels, with those of the merged playlists and aliases that
/// output them (after a change to the AED profile its channels inherit).
pub async fn clear_cache_for_group(group_id: i64, playlist_id: i64) -> laravel::Result<()> {
    let customs: Vec<i64> = db::table("channel_custom_playlist as ccp")
        .join("channels as c", col("c.id").eq(col("ccp.channel_id")))
        .filter(col("c.group_id").eq(group_id))
        .distinct()
        .pluck("ccp.custom_playlist_id")
        .await?;
    clear_with_dependents(&[playlist_id], &customs).await
}

/// `EpgCacheService::clearForAedProfile()`: the cached EPG files of every playlist whose
/// guide uses the AED profile, through a channel or its group. The guide builds the profile's
/// programmes, so a cached file keeps the old ones until it's cleared (after a save, #1930).
pub async fn clear_cache_for_aed_profile(aed_profile_id: i64) -> laravel::Result<()> {
    aed_profile_cache_targets(aed_profile_id).await?.clear().await
}

/// The playlists whose cached guides an AED profile's programmes are in, as source and custom
/// playlists (their merged playlists and aliases follow when cleared).
pub struct CacheTargets {
    sources: Vec<i64>,
    customs: Vec<i64>,
}

impl CacheTargets {
    /// Their cached EPG files, with those of the merged playlists and aliases that output them.
    pub async fn clear(&self) -> laravel::Result<()> {
        clear_with_dependents(&self.sources, &self.customs).await
    }
}

/// `EpgCacheService::aedProfileCacheTargets()`: the playlists [`clear_cache_for_aed_profile`]
/// clears, found before a delete nulls the channels' and groups' references to the profile and
/// cleared after it.
pub async fn aed_profile_cache_targets(aed_profile_id: i64) -> laravel::Result<CacheTargets> {
    let profile_groups = db::table("groups")
        .select(["id"])
        .filter(col("aed_profile_id").eq(aed_profile_id));

    // Source playlists owning a channel or group with the profile
    let mut sources: Vec<i64> = db::table("groups")
        .filter(col("aed_profile_id").eq(aed_profile_id) & col("playlist_id").is_not_null())
        .distinct()
        .pluck("playlist_id")
        .await?;
    let channel_sources: Vec<i64> = db::table("channels")
        .filter(col("aed_profile_id").eq(aed_profile_id) & col("playlist_id").is_not_null())
        .distinct()
        .pluck("playlist_id")
        .await?;
    for id in channel_sources {
        if !sources.contains(&id) {
            sources.push(id);
        }
    }

    // Custom playlists containing any of those channels
    let customs: Vec<i64> = db::table("channel_custom_playlist as ccp")
        .join("channels as c", col("c.id").eq(col("ccp.channel_id")))
        .filter(col("c.aed_profile_id").eq(aed_profile_id) | col("c.group_id").is_in(profile_groups))
        .distinct()
        .pluck("ccp.custom_playlist_id")
        .await?;
    Ok(CacheTargets { sources, customs })
}

/// `withDependentPlaylists()`, then `bulkDeleteCacheFiles()`: the source and custom
/// playlists' cached EPG files, with those of the merged playlists and aliases that output them.
async fn clear_with_dependents(sources: &[i64], customs: &[i64]) -> laravel::Result<()> {
    let merged: Vec<i64> = if sources.is_empty() {
        Vec::new()
    } else {
        db::table("merged_playlist_playlist")
            .filter(col("playlist_id").is_in(sources.iter().copied()))
            .distinct()
            .pluck("merged_playlist_id")
            .await?
    };
    let aliases: Vec<i64> = match (sources.is_empty(), customs.is_empty()) {
        (true, true) => Vec::new(),
        (false, true) => alias_ids(col("playlist_id").is_in(sources.iter().copied())).await?,
        (true, false) => alias_ids(col("custom_playlist_id").is_in(customs.iter().copied())).await?,
        (false, false) => {
            alias_ids(
                col("playlist_id").is_in(sources.iter().copied())
                    | col("custom_playlist_id").is_in(customs.iter().copied()),
            )
            .await?
        }
    };

    bulk_delete_cache_files(&[
        ("playlists", sources),
        ("custom_playlists", customs),
        ("merged_playlists", &merged),
        ("playlist_aliases", &aliases),
    ])
    .await
}

/// Clears a saved playlist's cached guide, and those of the aliases that inherit its output, when
/// a column in `changed` alters the guide's channel ids or its generated programmes (#1983).
/// Forced numbering (or the number sort while it's on) only alters number-based ids, as in
/// `EpgCacheService::clearIfTvgIdsRenumbered()`.
pub async fn clear_cache_for_output_change(
    table: &str,
    owner_column: &str,
    id: i64,
    changed: &[&str],
    id_channel_by: &str,
    force_channel_numbering: bool,
) -> laravel::Result<()> {
    const GUIDE_COLUMNS: [&str; 8] = [
        "id_channel_by",
        "auto_channel_increment",
        "channel_start",
        "dummy_epg",
        "dummy_epg_category",
        "dummy_epg_length",
        "dummy_epg_days",
        "dummy_epg_fallback_order",
    ];
    let renumbered = id_channel_by == "number"
        && (changed.contains(&"force_channel_numbering")
            || (force_channel_numbering && changed.contains(&"sort_by_channel_number")));
    if !renumbered && !changed.iter().any(|column| GUIDE_COLUMNS.contains(column)) {
        return Ok(());
    }
    let aliases: Vec<i64> = db::table("playlist_aliases")
        .filter(col(owner_column).eq(id))
        .pluck("id")
        .await?;
    bulk_delete_cache_files(&[(table, &[id]), ("playlist_aliases", &aliases)]).await
}

/// `EpgCacheService::clearForCustomPlaylistId()`: the custom playlist's cached EPG files and
/// its aliases'.
pub async fn clear_cache_for_custom_playlist_id(custom_playlist_id: i64) -> laravel::Result<()> {
    let aliases: Vec<i64> = db::table("playlist_aliases")
        .filter(col("custom_playlist_id").eq(custom_playlist_id))
        .pluck("id")
        .await?;
    bulk_delete_cache_files(&[
        ("custom_playlists", &[custom_playlist_id]),
        ("playlist_aliases", &aliases),
    ])
    .await
}

/// Clears the served files of every playlist a guide's channels are mapped in.
pub async fn clear_guide_cache(guide: &crate::models::Epg) -> laravel::Result<()> {
    for (table, id) in guide.all_playlists().await? {
        bulk_delete_cache_files(&[(table, &[id])]).await?;
    }
    Ok(())
}

/// `EpgCacheService::bulkDeleteCacheFiles()`: each playlist's cached EPG files (by its
/// `getTable()`); Storage::delete() skips files that aren't there.
pub async fn bulk_delete_cache_files(tables: &[(&str, &[i64])]) -> laravel::Result<()> {
    let disk = laravel::storage::disk("local")?;
    for (table, ids) in tables {
        for id in *ids {
            for compressed in [false, true] {
                let _ = disk.delete(&cache_file(table, *id, compressed)).await;
            }
        }
    }
    Ok(())
}

async fn alias_ids(condition: db::Condition) -> laravel::Result<Vec<i64>> {
    db::table("playlist_aliases")
        .filter(condition)
        .distinct()
        .pluck("id")
        .await
}
