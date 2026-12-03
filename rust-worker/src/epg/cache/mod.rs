//! The XMLTV parse of `EpgCacheService::cacheEpgData()` (its `parseAndSaveEpgDataSinglePass()`):
//! `channels.json` and the `programmes.sqlite` store in the EPG's versioned cache directory.
//! The editor keeps everything around it: clearing flags, `metadata.json`, the EPG's cache
//! fields, the DVR `epg_programmes` population and the follow-up jobs.

mod channels;
mod datetime;
mod episode;
mod programme;
mod store;
mod subtree;
pub(crate) mod url;

use std::collections::HashSet;
use std::io::BufRead;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};

use laravel::time::tz::TimeZone;
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::Serialize;

use self::channels::{CachedChannel, ChannelsFile};
use self::programme::Programme;
use self::store::StoreWriter;
use self::subtree::{Node, Subtree};
use crate::epg::xmltv;
use crate::support::strings;

/// `EpgCacheService::MAX_PROGRAMMES`
const MAX_PROGRAMMES: usize = 10_000_000;

/// How often (in channels plus programmes) progress is reported, like the editor's loop.
const PROGRESS_EVERY: usize = 5000;

pub struct BuildOptions {
    pub file: PathBuf,
    /// The versioned cache directory (`epg-cache/{uuid}/v2`), already created and empty.
    pub cache_dir: PathBuf,
    /// The editor's app timezone, for the per-day `date` buckets.
    pub timezone: TimeZone,
    pub progress_ceiling: i64,
    pub total_channels: i64,
    pub total_programmes: i64,
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct DateRange {
    pub min_date: Option<String>,
    pub max_date: Option<String>,
}

/// The `$stats` array `parseAndSaveEpgDataSinglePass()` returns.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct BuildStats {
    pub channels: usize,
    /// Duplicates never reach the store, so they don't count.
    pub programmes: usize,
    pub date_count: usize,
    pub date_range: DateRange,
    pub duplicates_removed: u64,
}

/// Parses the XMLTV file into the cache directory. `progress` receives the cache progress
/// percentage as parsing advances, for the caller to report.
pub fn build(options: &BuildOptions, progress: &AtomicI64) -> Result<BuildStats, String> {
    let input = xmltv::open(&options.file).map_err(|error| error.to_string())?;
    let mut store =
        StoreWriter::begin(&options.cache_dir.join("programmes.sqlite")).map_err(|error| error.to_string())?;
    let mut channels = ChannelsFile::new(options.cache_dir.join("channels.json"));

    match parse(input, options, &mut store, &mut channels, progress) {
        Ok(mut stats) => {
            channels.flush().map_err(|error| error.to_string())?;
            stats.duplicates_removed = store.finish()?;
            stats.programmes -= stats.duplicates_removed as usize;
            Ok(stats)
        }
        Err(error) => {
            store.discard();
            Err(error)
        }
    }
}

fn parse(
    input: impl BufRead,
    options: &BuildOptions,
    store: &mut StoreWriter,
    channels: &mut ChannelsFile,
    progress: &AtomicI64,
) -> Result<BuildStats, String> {
    let mut reader = Reader::from_reader(input);
    let mut stats = BuildStats::default();
    let mut programme_count = 0usize;
    let mut processed_dates = HashSet::new();
    let mut last_progress_update = 0usize;
    let mut buf = Vec::new();

    loop {
        // Read errors end the parse quietly, like the editor's `@$reader->read()`
        let (start, empty) = match reader.read_event_into(&mut buf) {
            Ok(Event::Start(start)) => (start.into_owned(), false),
            Ok(Event::Empty(start)) => (start.into_owned(), true),
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {
                buf.clear();
                continue;
            }
        };
        buf.clear();

        match start.name().as_ref() {
            "channel" => {
                let Ok(subtree) = Subtree::read(&mut reader, &start, empty) else {
                    break;
                };
                if let Some(channel) = cached_channel(&subtree) {
                    channels.add(channel).map_err(|error| error.to_string())?;
                    stats.channels += 1;
                }
            }
            "programme" => {
                programme_count += 1;
                if programme_count > MAX_PROGRAMMES {
                    tracing::warn!("Programme processing limit reached at {programme_count}");
                    break;
                }

                let Ok(subtree) = Subtree::read(&mut reader, &start, empty) else {
                    break;
                };
                let Some(row) = programme_row(&subtree, &options.timezone) else {
                    continue;
                };

                let date = row.date.clone();
                let range = &mut stats.date_range;
                if range.min_date.as_ref().is_none_or(|min| date < *min) {
                    range.min_date = Some(date.clone());
                }
                if range.max_date.as_ref().is_none_or(|max| date > *max) {
                    range.max_date = Some(date.clone());
                }

                if !strings::falsy(&row.programme.title) {
                    store
                        .insert(&row.channel_id, &date, row.start, row.stop, &row.programme.to_json())
                        .map_err(|error| error.to_string())?;
                    processed_dates.insert(date);
                }

                let total_processed = stats.channels + programme_count;
                if total_processed - last_progress_update >= PROGRESS_EVERY {
                    progress.store(progress_for(options, total_processed), Ordering::Relaxed);
                    last_progress_update = total_processed;
                }
            }
            _ => {}
        }
    }

    stats.programmes = programme_count;
    stats.date_count = processed_dates.len();

    Ok(stats)
}

/// A `<channel>` as `channels.json` stores it; `None` for an empty id.
fn cached_channel(subtree: &Subtree) -> Option<CachedChannel> {
    // "0" is a valid id: `trim($reader->getAttribute('id') ?? '')`
    let id = strings::trim(subtree.root().attribute("id").unwrap_or("")).to_string();
    let mut channel = CachedChannel {
        id,
        display_name: String::new(),
        icon: String::new(),
        lang: "en".into(),
    };

    for node in &subtree.nodes {
        let Node::Start(index) = node else { continue };
        let element = &subtree.elements[*index];
        match element.name.as_str() {
            "display-name" if strings::falsy(&channel.display_name) => {
                channel.display_name = strings::trim(strings::or_empty(&element.text)).to_string();
                let lang = strings::trim(strings::or_empty(element.attribute("lang").unwrap_or("")));
                channel.lang = if strings::falsy(lang) { "en".into() } else { lang.into() };
            }
            "icon" => {
                channel.icon = strings::trim(strings::or_empty(element.attribute("src").unwrap_or(""))).to_string()
            }
            _ => {}
        }
    }

    (!channel.id.is_empty()).then_some(channel)
}

struct ProgrammeRow {
    channel_id: String,
    date: String,
    start: i64,
    stop: Option<i64>,
    programme: Programme,
}

/// `None` when the editor skips the programme (no channel, or no parseable start).
fn programme_row(subtree: &Subtree, timezone: &TimeZone) -> Option<ProgrammeRow> {
    let root = subtree.root();
    let channel_id = strings::trim(root.attribute("channel").unwrap_or(""));
    let start_value = strings::trim(root.attribute("start").unwrap_or(""));
    let stop_value = strings::trim(root.attribute("stop").unwrap_or(""));
    if channel_id.is_empty() || start_value.is_empty() {
        return None;
    }

    let start = datetime::parse(start_value)?;
    let stop = if strings::falsy(stop_value) {
        None
    } else {
        datetime::parse(stop_value)
    };

    Some(ProgrammeRow {
        channel_id: channel_id.to_string(),
        date: datetime::local_date(start, timezone)?,
        start,
        stop,
        programme: Programme::from_subtree(subtree),
    })
}

/// `min($ceiling, round(($processed / $estimatedTotal) * $ceiling))`, or the ceiling when no
/// estimate is known.
fn progress_for(options: &BuildOptions, total_processed: usize) -> i64 {
    let estimated_total = options.total_channels + options.total_programmes;
    if estimated_total <= 0 {
        return options.progress_ceiling;
    }

    let progress = (total_processed as f64 / estimated_total as f64 * options.progress_ceiling as f64).round() as i64;
    progress.min(options.progress_ceiling)
}
