//! `EpgGenerateController::processEpgWithXmlReader()`: an EPG's programmes read straight from
//! its XMLTV file, for an EPG without a usable programme cache. Each mapped `<programme>` is
//! copied as libxml serializes it, with its channel swapped for the playlist channel's, its
//! times shifted by the channel's `tvg_shift`, and its `<episode-num>`s normalized.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use laravel::time::civil::DateTime;
use laravel::time::tz::{Offset, TimeZone};
use laravel::time::{Span, ZonedDateTime};
use quick_xml::Reader;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesStart, Event};

use super::epg::Mapped;
use crate::epg::cache::episode;
use crate::epg::merge::{attribute_escape, open_tag, outer_xml, text_escape};
use crate::epg::xmltv;
use crate::notifications::Notification;
use crate::support::{hash, strings};

/// The EPG columns the file is found from.
#[derive(Debug, Clone, Default)]
pub(super) struct EpgFile {
    pub name: String,
    pub user_id: i64,
    pub url: Option<String>,
    pub uploads: Option<String>,
    pub file_path: Option<String>,
    pub is_schedules_direct: bool,
}

/// Where the file is, `None` (after telling the EPG's owner, when nothing names one) when
/// there's nothing to read.
pub(super) async fn locate(epg: &EpgFile, playlist_name: &str, disk: &Path) -> laravel::Result<Option<PathBuf>> {
    let local = |path: &Option<String>| disk.join(path.as_deref().unwrap_or_default());
    let url = epg.url.as_deref().filter(|url| !url.is_empty());
    let mut error = None;
    let path = if url.is_some_and(|url| url.starts_with("http")) {
        let path = local(&epg.file_path);
        if !path.is_file() {
            tracing::warn!(
                "EPG source file not found on disk for EPG \"{}\": {}",
                epg.name,
                path.display()
            );
            return Ok(None);
        }
        Some(path)
    } else if let Some(uploads) = epg.uploads.as_deref().filter(|uploads| !uploads.is_empty())
        && disk.join(uploads).exists()
    {
        Some(disk.join(uploads))
    } else if let Some(url) = url {
        // An unprivileged owner's path stays unread, as in `Epg::readable_local_path()`
        if !crate::models::User::reads_local_paths(epg.user_id).await? {
            tracing::warn!(
                "Local EPG path skipped for EPG \"{}\": its owner isn't an admin",
                epg.name
            );
            return Ok(None);
        }
        Some(PathBuf::from(url))
    } else if epg.is_schedules_direct {
        let path = local(&epg.file_path);
        if path.exists() {
            Some(path)
        } else {
            tracing::warn!(
                "SchedulesDirect EPG source file not found on disk for EPG \"{}\": {}",
                epg.name,
                path.display()
            );
            error = Some(
                "SchedulesDirect EPG source file is missing from local storage. Please sync the EPG and try again.",
            );
            None
        }
    } else {
        None
    };

    if path.is_none() {
        let error = error.unwrap_or(
            "Invalid EPG file. Unable to read or download an associated EPG file. Please check the URL or uploaded file and try again.",
        );
        let notification = Notification::danger()
            .title(format!(
                "Error generating epg data for playlist \"{playlist_name}\" using EPG \"{}\"",
                epg.name
            ))
            .body(error);
        notification.send_to_database(epg.user_id).await?;
        notification.broadcast(epg.user_id).await;
    }
    Ok(path)
}

/// Streams the file's mapped programmes to `send`, in the file's order.
pub(super) fn programmes(
    path: &Path,
    mappings: &HashMap<String, Vec<Mapped>>,
    timezone: &TimeZone,
    mut send: impl FnMut(String) -> laravel::Result<()>,
) -> laravel::Result<()> {
    let input = match xmltv::open(path) {
        Ok(input) => input,
        Err(_) => {
            tracing::warn!("Failed to open EPG file for XMLReader: {}", path.display());
            return Ok(());
        }
    };
    let mut reader = Reader::from_reader(input);
    // A feed repeating the exact same <programme> (as the cache build dedupes) has it output
    // once; only mapped programmes are tracked
    let mut seen: HashSet<String> = HashSet::new();
    let mut buf = Vec::new();
    let mut buffer = String::new();
    loop {
        let (start, empty) = match reader.read_event_into(&mut buf) {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(start)) => (start.into_owned(), false),
            Ok(Event::Empty(start)) => (start.into_owned(), true),
            Ok(_) => {
                buf.clear();
                continue;
            }
        };
        buf.clear();
        if start.name().as_ref() != "programme" {
            continue;
        }
        let channel_id = strings::trim(&xmltv::attribute(&start, "channel").unwrap_or_default()).to_owned();
        if channel_id.is_empty() || channel_id == "0" {
            continue;
        }
        let Some(mapped) = mappings.get(&channel_id) else {
            continue;
        };

        let mut xml = String::new();
        if !outer_xml(&mut reader, &start, empty, &mut xml) {
            break;
        }
        if !seen.insert(hash::md5(&xml)) {
            continue;
        }
        let Some(mut programme) = Programme::read(&xml) else {
            continue;
        };
        let original_start = programme.attribute("start").unwrap_or_default();
        let original_stop = programme.attribute("stop").unwrap_or_default();
        for mapped in mapped {
            programme.set("channel", mapped.tvg_id.clone());
            if mapped.tvg_shift != 0 {
                for (name, original) in [("start", &original_start), ("stop", &original_stop)] {
                    if !original.is_empty() {
                        let shifted = shift(original, mapped.tvg_shift, timezone).unwrap_or_else(|| original.clone());
                        programme.set(name, shifted);
                    }
                }
            } else {
                programme.set("start", original_start.clone());
                programme.set("stop", original_stop.clone());
            }
            buffer.push_str("  ");
            programme.write(&mut buffer);
            buffer.push('\n');
        }
        if buffer.len() > 65_536 {
            send(std::mem::take(&mut buffer))?;
        }
    }
    if !buffer.is_empty() {
        send(buffer)?;
    }
    Ok(())
}

/// A `<programme>` as the DOM holds it: its attributes, in order, and its serialized children
/// (`None` without any).
struct Programme {
    name: String,
    attributes: Vec<(String, String)>,
    body: Option<String>,
}

impl Programme {
    /// The element `outer_xml()` serialized, its direct `<episode-num>`s normalized
    /// (`normalizeEpisodeNumbers()`).
    fn read(xml: &str) -> Option<Self> {
        let mut reader = Reader::from_str(xml);
        let (root, empty) = match reader.read_event().ok()? {
            Event::Start(start) => (start, false),
            Event::Empty(start) => (start, true),
            _ => return None,
        };
        let name = root.name().as_ref().to_owned();
        let attributes = root
            .attributes()
            .with_checks(false)
            .flatten()
            .map(|attribute| {
                let value = attribute
                    .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .map(|value| value.into_owned())
                    .unwrap_or_default();
                (attribute.key.as_ref().to_owned(), value)
            })
            .collect();
        if empty {
            return Some(Self {
                name,
                attributes,
                body: None,
            });
        }

        let mut body = String::new();
        let mut cursor = reader.buffer_position() as usize;
        let mut depth = 1usize;
        loop {
            let before = reader.buffer_position() as usize;
            match reader.read_event().ok()? {
                Event::Eof => return None,
                Event::Start(element) if depth == 1 && element.name().as_ref() == "episode-num" => {
                    body.push_str(&xml[cursor..before]);
                    let text = text_content(&mut reader)?;
                    episode_num(&element, &text, &mut body);
                    cursor = reader.buffer_position() as usize;
                }
                Event::Empty(element) if depth == 1 && element.name().as_ref() == "episode-num" => {
                    body.push_str(&xml[cursor..before]);
                    episode_num(&element, "", &mut body);
                    cursor = reader.buffer_position() as usize;
                }
                Event::Start(_) => depth += 1,
                Event::End(_) => {
                    depth -= 1;
                    if depth == 0 {
                        body.push_str(&xml[cursor..before]);
                        break;
                    }
                }
                _ => {}
            }
        }
        Some(Self {
            name,
            attributes,
            body: (!body.is_empty()).then_some(body),
        })
    }

    fn attribute(&self, name: &str) -> Option<String> {
        self.attributes
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    }

    /// `setAttribute()`: in place, or added last.
    fn set(&mut self, name: &str, value: String) {
        match self.attributes.iter_mut().find(|(key, _)| key == name) {
            Some((_, existing)) => *existing = value,
            None => self.attributes.push((name.to_owned(), value)),
        }
    }

    /// `saveXML($item)`.
    fn write(&self, out: &mut String) {
        out.push('<');
        out.push_str(&self.name);
        for (key, value) in &self.attributes {
            out.push(' ');
            out.push_str(key);
            out.push_str("=\"");
            out.push_str(&attribute_escape(value));
            out.push('"');
        }
        match &self.body {
            Some(body) => {
                out.push('>');
                out.push_str(body);
                out.push_str("</");
                out.push_str(&self.name);
                out.push('>');
            }
            None => out.push_str("/>"),
        }
    }
}

/// An `<episode-num>`'s replacement: nothing when it doesn't normalize, else the element
/// with its text set to the normalized value.
fn episode_num(element: &BytesStart<'_>, text: &str, out: &mut String) {
    let system = xmltv::attribute(element, "system");
    let Some(normalized) = episode::normalize(system.as_deref(), text) else {
        return;
    };
    open_tag(element, out);
    out.push('>');
    text_escape(&normalized.value, out);
    out.push_str("</episode-num>");
}

/// `textContent` of the element whose start was just read, reading to its end.
fn text_content(reader: &mut Reader<&[u8]>) -> Option<String> {
    let mut text = String::new();
    let mut depth = 1usize;
    loop {
        match reader.read_event().ok()? {
            Event::Eof => return None,
            Event::Start(_) => depth += 1,
            Event::End(_) => {
                depth -= 1;
                if depth == 0 {
                    return Some(text);
                }
            }
            Event::Text(content) => text.push_str(&content.xml10_content()),
            Event::CData(data) => text.push_str(&data),
            Event::GeneralRef(entity) => match entity.resolve_char_ref().ok()? {
                Some(character) => text.push(character),
                None => text.push_str(resolve_predefined_entity(&entity)?),
            },
            _ => {}
        }
    }
}

/// `str_replace(':', '', Carbon::parse($time)->addHours($shift)->format('YmdHis O'))` of an
/// XMLTV time: in its own offset, or the app timezone without one. `None` when it doesn't
/// parse (the time is kept).
fn shift(time: &str, hours: i64, timezone: &TimeZone) -> Option<String> {
    let time = strings::trim(time);
    let digits = time.get(..14)?;
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let local: DateTime = format!(
        "{}-{}-{}T{}:{}:{}",
        &digits[0..4],
        &digits[4..6],
        &digits[6..8],
        &digits[8..10],
        &digits[10..12],
        &digits[12..14]
    )
    .parse()
    .ok()?;
    let rest = strings::trim(&time[14..]);
    let zone = if rest.is_empty() {
        timezone.clone()
    } else {
        let bytes = rest.as_bytes();
        if bytes.len() != 5 || !matches!(bytes[0], b'+' | b'-') || !bytes[1..].iter().all(u8::is_ascii_digit) {
            return None;
        }
        let seconds = rest[1..3].parse::<i32>().ok()? * 3600 + rest[3..5].parse::<i32>().ok()? * 60;
        TimeZone::fixed(Offset::from_seconds(if bytes[0] == b'-' { -seconds } else { seconds }).ok()?)
    };
    let shifted: ZonedDateTime = local
        .to_zoned_datetime(zone)
        .ok()?
        .checked_add(Span::new().hours(hours))
        .ok()?;
    Some(shifted.strftime("%Y%m%d%H%M%S %z").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rewritten(xml: &str) -> String {
        let mut out = String::new();
        Programme::read(xml).unwrap().write(&mut out);
        out
    }

    #[test]
    fn normalizes_direct_episode_numbers() {
        assert_eq!(
            rewritten(
                "<programme channel=\"a\"><title>T</title>\n    <episode-num system=\"xmltv_ns\">bad</episode-num>\n    <episode-num system=\"onscreen\"> S1E2 </episode-num></programme>"
            ),
            "<programme channel=\"a\"><title>T</title>\n    \n    <episode-num system=\"onscreen\">S1E2</episode-num></programme>"
        );
        assert_eq!(
            rewritten("<programme channel=\"a\"><episode-num/></programme>"),
            "<programme channel=\"a\"/>"
        );
    }

    #[test]
    fn sets_attributes_in_place_or_last() {
        let mut programme = Programme::read("<programme start=\"1\" channel=\"a\"/>").unwrap();
        programme.set("channel", "b&c".into());
        programme.set("stop", String::new());
        let mut out = String::new();
        programme.write(&mut out);
        assert_eq!(out, "<programme start=\"1\" channel=\"b&amp;c\" stop=\"\"/>");
    }

    #[test]
    fn shifts_times_in_their_offset() {
        assert_eq!(
            shift("20260101230000 +0200", 2, &TimeZone::UTC).as_deref(),
            Some("20260102010000 +0200")
        );
        assert_eq!(shift("garbage", 2, &TimeZone::UTC), None);
    }
}
