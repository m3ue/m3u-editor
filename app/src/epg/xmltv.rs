//! Streaming XMLTV channel parser, ported from the editor's `ProcessEpgImport` job.
//!
//! The PHP job's observable behavior is kept on purpose (including PHP quirks such as
//! `"0"` being falsy and `trim(null)` returning `""`) so both implementations write
//! identical `epg_channels` rows for the same file.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use crate::support::strings;
use flate2::read::MultiGzDecoder;
use md5::{Digest, Md5};
use quick_xml::Reader;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesStart, Event};

/// Matches `ProcessEpgImport::$maxItems`.
pub const MAX_CHANNELS: usize = 50_000;

/// Matches `Str::limit($rawDisplayName, 500, '')` for the `name` column.
const NAME_LIMIT: usize = 500;

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedChannel {
    pub channel_id: String,
    pub source_id: String,
    pub name: Option<String>,
    pub display_name: Option<String>,
    pub lang: Option<String>,
    pub icon: Option<String>,
    pub additional_display_names: Option<Vec<String>>,
}

#[derive(Debug, Default)]
pub struct ParsedFeed {
    pub channels: Vec<ParsedChannel>,
    pub programme_count: usize,
    /// False when the file was cut off or broken partway through.
    pub read_to_end: bool,
    pub error: Option<String>,
}

/// Opens a plain or gzipped XMLTV file, like PHP's `compress.zlib://` wrapper does.
pub fn open(path: &Path) -> std::io::Result<Box<dyn BufRead + Send>> {
    let mut file = BufReader::with_capacity(256 * 1024, File::open(path)?);
    let is_gzip = file.fill_buf()?.starts_with(&[0x1f, 0x8b]);

    Ok(if is_gzip {
        Box::new(BufReader::with_capacity(256 * 1024, MultiGzDecoder::new(file)))
    } else {
        Box::new(file)
    })
}

pub fn parse(input: impl BufRead, epg_id: i64, user_id: i64) -> ParsedFeed {
    let mut reader = Reader::from_reader(input);
    let mut feed = ParsedFeed::default();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut buf = Vec::new();

    loop {
        if feed.channels.len() >= MAX_CHANNELS {
            feed.read_to_end = true;
            break;
        }

        let event = match reader.read_event_into(&mut buf) {
            Ok(event) => event,
            Err(error) => {
                feed.error = Some(format!("at byte {}: {error}", reader.error_position()));
                break;
            }
        };

        match event {
            Event::Eof => {
                // quick-xml reads to the end of the data without complaining about open tags
                if !feed.read_to_end {
                    feed.error = Some(format!("at byte {}: premature end of data", reader.buffer_position()));
                }
                break;
            }
            Event::End(end) if end.name().as_ref() == "tv" => feed.read_to_end = true,
            Event::Empty(start) if start.name().as_ref() == "tv" => feed.read_to_end = true,
            Event::Start(start) | Event::Empty(start) if start.name().as_ref() == "programme" => {
                feed.programme_count += 1;
            }
            Event::Start(start) if start.name().as_ref() == "channel" => {
                let start = start.into_owned();
                buf.clear();
                match read_channel(&mut reader, &start, &mut buf) {
                    Ok(channel) => push_channel(&mut feed, &mut seen, channel, epg_id, user_id),
                    Err(error) => {
                        feed.error = Some(error.to_string());
                        break;
                    }
                }
            }
            Event::Empty(start) if start.name().as_ref() == "channel" => {
                let channel = RawChannel {
                    channel_id: channel_id_of(&start),
                    ..RawChannel::default()
                };
                push_channel(&mut feed, &mut seen, channel, epg_id, user_id);
            }
            _ => {}
        }

        buf.clear();
    }

    feed
}

#[derive(Default)]
struct RawChannel {
    channel_id: String,
    name: Option<String>,
    display_name: Option<String>,
    lang: Option<String>,
    icon: Option<String>,
    additional_display_names: Vec<String>,
}

fn read_channel<R: BufRead>(
    reader: &mut Reader<R>,
    start: &BytesStart<'_>,
    buf: &mut Vec<u8>,
) -> quick_xml::Result<RawChannel> {
    let mut channel = RawChannel {
        channel_id: channel_id_of(start),
        ..RawChannel::default()
    };

    loop {
        match reader.read_event_into(buf)? {
            Event::End(end) if end.name().as_ref() == "channel" => return Ok(channel),
            Event::Eof => {
                return Err(quick_xml::Error::Io(std::sync::Arc::new(
                    std::io::ErrorKind::UnexpectedEof.into(),
                )));
            }
            Event::Start(element) if element.name().as_ref() == "display-name" => {
                let lang = strings::trim(&attribute(&element, "lang").unwrap_or_default()).to_string();
                let element = element.into_owned();
                buf.clear();
                let text = read_text(reader, &element, buf)?;
                add_display_name(&mut channel, text, lang);
            }
            Event::Empty(element) if element.name().as_ref() == "display-name" => {
                let lang = strings::trim(&attribute(&element, "lang").unwrap_or_default()).to_string();
                add_display_name(&mut channel, String::new(), lang);
            }
            Event::Start(element) | Event::Empty(element) if element.name().as_ref() == "icon" => {
                channel.icon = Some(strings::trim(&attribute(&element, "src").unwrap_or_default()).to_string());
            }
            _ => {}
        }
        buf.clear();
    }
}

fn add_display_name(channel: &mut RawChannel, raw: String, lang: String) {
    let raw = strings::trim(&raw);

    // PHP: `if (! $elementData['display_name'])`, so "" and "0" count as missing.
    if channel.display_name.as_deref().is_none_or(strings::falsy) {
        channel.name = Some(sanitize_utf8(&php_str_limit(raw, NAME_LIMIT)));
        channel.display_name = Some(sanitize_utf8(raw));
        channel.lang = Some(lang);
    } else {
        channel.additional_display_names.push(sanitize_utf8(raw));
    }
}

/// Collects every text and CDATA descendant, like `XMLReader::readString()`.
fn read_text<R: BufRead>(
    reader: &mut Reader<R>,
    start: &BytesStart<'_>,
    buf: &mut Vec<u8>,
) -> quick_xml::Result<String> {
    let name = start.name().as_ref().to_string();
    let mut depth = 0usize;
    let mut text = String::new();

    loop {
        match reader.read_event_into(buf)? {
            Event::Text(chunk) => text.push_str(&chunk.xml10_content()),
            Event::CData(chunk) => text.push_str(&chunk),
            Event::GeneralRef(entity) => {
                if let Some(ch) = entity.resolve_char_ref()? {
                    text.push(ch);
                } else if let Some(value) = resolve_predefined_entity(&entity) {
                    text.push_str(value);
                }
            }
            Event::Start(inner) if inner.name().as_ref() == name => depth += 1,
            Event::End(end) if end.name().as_ref() == name => {
                if depth == 0 {
                    return Ok(text);
                }
                depth -= 1;
            }
            Event::Eof => return Ok(text),
            _ => {}
        }
        buf.clear();
    }
}

fn push_channel(feed: &mut ParsedFeed, seen: &mut HashMap<String, usize>, raw: RawChannel, epg_id: i64, user_id: i64) {
    let channel_id = sanitize_utf8(strings::trim(&raw.channel_id));

    // The XMLTV DTD allows any nonempty id, including "0", so only "" is invalid.
    if channel_id.is_empty() {
        return;
    }

    let global_key = format!("{channel_id}|{epg_id}|{user_id}");
    let count = seen.entry(channel_id.clone()).or_insert(0);
    let source_id = if *count == 0 {
        md5_hex(&global_key)
    } else {
        md5_hex(&format!("{global_key}:dup:{count}"))
    };
    *count += 1;

    feed.channels.push(ParsedChannel {
        channel_id,
        source_id,
        name: raw.name,
        display_name: raw.display_name,
        lang: raw.lang,
        icon: raw.icon,
        additional_display_names: (!raw.additional_display_names.is_empty()).then_some(raw.additional_display_names),
    });
}

fn channel_id_of(start: &BytesStart<'_>) -> String {
    attribute(start, "id").unwrap_or_default()
}

pub(crate) fn attribute(element: &BytesStart<'_>, name: &str) -> Option<String> {
    element
        .attributes()
        .with_checks(false)
        .flatten()
        .find(|attr| attr.key.as_ref() == name)
        .and_then(|attr| attr.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok())
        .map(|value| value.into_owned())
}

fn md5_hex(value: &str) -> String {
    Md5::digest(value.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `Str::limit($value, $limit, '')`, measured in characters.
fn php_str_limit(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_string();
    }
    value.chars().take(limit).collect::<String>().trim_end().to_string()
}

/// `ProcessEpgImport::sanitizeUtf8`: input is already valid UTF-8 here, so this only
/// strips control characters other than tab, newline and carriage return.
fn sanitize_utf8(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !matches!(ch, '\x00'..='\x08' | '\x0B' | '\x0C' | '\x0E'..='\x1F' | '\x7F'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_str(xml: &str) -> ParsedFeed {
        parse(xml.as_bytes(), 7, 1)
    }

    #[test]
    fn reads_channels_and_counts_programmes() {
        let feed = parse_str(
            r#"<?xml version="1.0"?><!DOCTYPE tv SYSTEM "xmltv.dtd"><tv>
            <channel id=" cnn.us "><display-name lang="en">CNN &amp; Friends</display-name>
              <display-name>CNN HD</display-name><icon src="http://x/cnn.png"/></channel>
            <channel id=""><display-name>No id</display-name></channel>
            <programme channel="cnn.us" start="1"/><programme channel="cnn.us" start="2"></programme>
            </tv>"#,
        );

        assert!(feed.read_to_end);
        assert_eq!(feed.programme_count, 2);
        assert_eq!(feed.channels.len(), 1);
        let channel = &feed.channels[0];
        assert_eq!(channel.channel_id, "cnn.us");
        assert_eq!(channel.display_name.as_deref(), Some("CNN & Friends"));
        assert_eq!(channel.lang.as_deref(), Some("en"));
        assert_eq!(channel.icon.as_deref(), Some("http://x/cnn.png"));
        assert_eq!(channel.additional_display_names, Some(vec!["CNN HD".to_string()]));
        assert_eq!(channel.source_id, md5_hex("cnn.us|7|1"));
    }

    #[test]
    fn keeps_duplicate_ids_with_dup_suffix() {
        let feed = parse_str(
            r#"<tv><channel id="a"><display-name>A</display-name></channel>
            <channel id="a"><display-name>A2</display-name></channel></tv>"#,
        );

        assert_eq!(feed.channels[0].source_id, md5_hex("a|7|1"));
        assert_eq!(feed.channels[1].source_id, md5_hex("a|7|1:dup:1"));
    }

    #[test]
    fn matches_php_falsy_and_trim_null_quirks() {
        let feed = parse_str(
            r#"<tv><channel id="0"><display-name>0</display-name><display-name lang="fr">Real</display-name>
            <icon/></channel></tv>"#,
        );

        let channel = &feed.channels[0];
        assert_eq!(channel.channel_id, "0");
        assert_eq!(channel.display_name.as_deref(), Some("Real"));
        assert_eq!(channel.lang.as_deref(), Some("fr"));
        assert_eq!(channel.icon.as_deref(), Some(""));
        assert_eq!(channel.additional_display_names, None);
    }

    #[test]
    fn flags_a_truncated_file() {
        let feed = parse_str(r#"<tv><channel id="a"><display-name>A</display-name></channel><chan"#);

        assert!(!feed.read_to_end);
        assert_eq!(feed.channels.len(), 1);
        assert!(feed.error.is_some());
    }
}
