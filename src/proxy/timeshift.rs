//! Catchup requests (`PlaylistService::isTimeshiftRequest()` and `generateTimeshiftUrl()`):
//! a live stream URL rewritten to the provider's archive for the requested window.

use std::sync::LazyLock;

use laravel::time::Timestamp;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use regex::{Captures, Regex};

use crate::http::input::Input;
use crate::support::{app_time, numbers};

/// What the catchup window is read from: the request's input (with the `/timeshift/`
/// route's merged fields).
pub fn is_timeshift_request(input: &Input) -> bool {
    input.filled("utc") || (input.filled("timeshift_duration") && input.filled("timeshift_date"))
}

/// The channel fields a catchup URL reads.
#[derive(Debug, Clone, Default)]
pub struct CatchupChannel {
    pub catchup: Option<String>,
    pub catchup_source: Option<String>,
}

/// `generateTimeshiftUrl()`: `provider_timezone` is the channel's source playlist's
/// `server_timezone`, else its account's reported timezone, else `Etc/UTC`. `None` where
/// PHP throws (an unparsable `timeshift_date`).
pub fn timeshift_url(
    input: &Input,
    stream_url: &str,
    provider_timezone: &str,
    app_timezone: &TimeZone,
    channel: Option<&CatchupChannel>,
) -> Option<String> {
    if !is_timeshift_request(input) {
        return Some(stream_url.to_owned());
    }
    let provider_tz = TimeZone::get(provider_timezone).ok()?;
    let now = app_time::instant();

    if input.filled("timeshift_duration") && input.filled("timeshift_date") {
        let duration = input.get("timeshift_duration").map_or(0, crate::support::json::int);
        let date = input.string("timeshift_date").unwrap_or_default();
        static XTREAM_DATE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^(\d{4})-(\d{2})-(\d{2}):(\d{2})-(\d{2})-(\d{2})$").unwrap());
        static NOT_STAMP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\d\-:]").unwrap());
        static SECONDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r":(\d{2})$").unwrap());
        let stamp = match XTREAM_DATE.captures(&date) {
            Some(m) => format!("{}-{}-{}:{}-{}", &m[1], &m[2], &m[3], &m[4], &m[5]),
            None => {
                let cleaned = NOT_STAMP.replace_all(&date, "");
                SECONDS.replacen(&cleaned, 1, "").into_owned()
            }
        };
        // The start is on the minute. PHP's `Carbon::createFromFormat('Y-m-d:H-i', ...)` took
        // now's seconds, so the same request sent a different start each time (#1911)
        let start = parse_stamp(&stamp, app_timezone)?;
        let start_epoch = start.as_second();
        let provider_stamp = start
            .to_zoned_datetime(provider_tz.clone())
            .strftime("%Y-%m-%d:%H-%M")
            .to_string();
        return Some(
            xtream_timeshift_url(stream_url, duration, &provider_stamp)
                .or_else(|| {
                    provider_catchup_url(
                        channel,
                        stream_url,
                        start_epoch,
                        duration * 60,
                        now.as_second(),
                        &provider_tz,
                    )
                })
                .unwrap_or_else(|| stream_url.to_owned()),
        );
    }

    let utc = input.string("utc").map_or(0, |utc| numbers::int(&utc));
    // `$request->query('lutc') ?? time()`: the real clock, not Carbon's
    let lutc = input.string("lutc").map_or_else(
        || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs() as i64)
        },
        |lutc| numbers::int(&lutc),
    );
    let offset = 1.max((((lutc - utc).max(0)) as f64 / 60.0).ceil() as i64);
    let stamp = Timestamp::from_second(utc)
        .ok()?
        .to_zoned_datetime(provider_tz.clone())
        .strftime("%Y-%m-%d:%H-%M")
        .to_string();
    Some(
        xtream_timeshift_url(stream_url, offset, &stamp)
            .or_else(|| provider_catchup_url(channel, stream_url, utc, (lutc - utc).max(0), lutc, &provider_tz))
            .unwrap_or_else(|| stream_url.to_owned()),
    )
}

fn parse_stamp(stamp: &str, timezone: &TimeZone) -> Option<Timestamp> {
    static STAMP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d{4})-(\d{1,2})-(\d{1,2}):(\d{1,2})-(\d{1,2})$").unwrap());
    let m = STAMP.captures(stamp)?;
    let part = |index: usize| m[index].parse::<i32>().ok();
    let local = DateTime::new(
        i16::try_from(part(1)?).ok()?,
        i8::try_from(part(2)?).ok()?,
        i8::try_from(part(3)?).ok()?,
        i8::try_from(part(4)?).ok()?,
        i8::try_from(part(5)?).ok()?,
        0,
        0,
    )
    .ok()?;
    local
        .to_zoned_datetime(timezone.clone())
        .ok()
        .map(|zoned| zoned.timestamp())
}

/// `xtreamTimeshiftUrl()`: `/live/u/p/<id>.<ext>` as `/timeshift/u/p/<minutes>/<stamp>/<id>.<ext>`.
fn xtream_timeshift_url(stream_url: &str, minutes: i64, stamp: &str) -> Option<String> {
    static LIVE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(https?://[^/]+)/live/([^/]+)/([^/]+)/([^/]+)\.([^/]+)$").unwrap());
    let m = LIVE.captures(stream_url)?;
    Some(format!(
        "{}/timeshift/{}/{}/{minutes}/{stamp}/{}.{}",
        &m[1], &m[2], &m[3], &m[4], &m[5]
    ))
}

/// `buildProviderCatchupUrl()`.
fn provider_catchup_url(
    channel: Option<&CatchupChannel>,
    stream_url: &str,
    start: i64,
    duration: i64,
    now: i64,
    timezone: &TimeZone,
) -> Option<String> {
    let template = catchup_source_template(channel?, stream_url)?;
    Some(apply_template(&template, start, duration, now, timezone))
}

/// `resolveCatchupSourceTemplate()`.
fn catchup_source_template(channel: &CatchupChannel, stream_url: &str) -> Option<String> {
    let mode = channel.catchup.as_deref().unwrap_or("").trim().to_lowercase();
    let source = channel.catchup_source.as_deref().unwrap_or("").trim().to_owned();
    static ABSOLUTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://").unwrap());
    match mode.as_str() {
        "shift" | "timeshift" => Some(format!(
            "{stream_url}{}utc={{utc}}&lutc={{lutc}}",
            if stream_url.contains('?') { '&' } else { '?' }
        )),
        "flussonic" | "flussonic-hls" | "flussonic-ts" | "fs" => {
            flussonic_source(stream_url, matches!(mode.as_str(), "flussonic-ts" | "fs"))
        }
        "xc" => xtream_codes_source(stream_url),
        _ if source.is_empty() => None,
        _ if ABSOLUTE.is_match(&source) => Some(source),
        _ => Some(format!("{stream_url}{source}")),
    }
}

/// `flussonicCatchupSource()`.
fn flussonic_source(stream_url: &str, ts: bool) -> Option<String> {
    static TYPED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(https?://[^/]+)/(.*)/([^/]*)(mpegts|\.m3u8)(\?.+=.+)?$").unwrap());
    static ANY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(https?://[^/]+)/(.*)/([^?]*)(\?.+=.+)?$").unwrap());
    if let Some(m) = TYPED.captures(stream_url) {
        let (host, channel, list, kind) = (&m[1], &m[2], &m[3], &m[4]);
        let query = m.get(5).map_or("", |query| query.as_str());
        if kind == "mpegts" {
            return Some(format!("{host}/{channel}/timeshift_abs-${{start}}.ts{query}"));
        }
        return Some(if list == "index" {
            format!("{host}/{channel}/timeshift_rel-{{offset:1}}.m3u8{query}")
        } else {
            format!("{host}/{channel}/{list}-timeshift_rel-{{offset:1}}.m3u8{query}")
        });
    }
    let m = ANY.captures(stream_url)?;
    let query = m.get(4).map_or("", |query| query.as_str());
    Some(if ts {
        format!("{}/{}/timeshift_abs-${{start}}.ts{query}", &m[1], &m[2])
    } else {
        format!("{}/{}/timeshift_rel-{{offset:1}}.m3u8{query}", &m[1], &m[2])
    })
}

/// `xtreamCodesCatchupSource()`.
fn xtream_codes_source(stream_url: &str) -> Option<String> {
    static XC: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(https?://[^/]+)/(?:live/)?([^/]+)/([^/]+)/([^/.]+)(\.m3u8?)?$").unwrap());
    let m = XC.captures(stream_url)?;
    let extension = m
        .get(5)
        .map(|ext| ext.as_str())
        .filter(|ext| !ext.is_empty())
        .unwrap_or(".ts");
    Some(format!(
        "{}/timeshift/{}/{}/{{duration:60}}/{{Y}}-{{m}}-{{d}}:{{H}}-{{M}}/{}{extension}",
        &m[1], &m[2], &m[3], &m[4]
    ))
}

/// `applyCatchupSourceTemplate()`: Kodi IPTV Simple's format specifiers.
fn apply_template(template: &str, start: i64, duration: i64, now: i64, timezone: &TimeZone) -> String {
    let end = start + duration;
    let offset = (now - start).max(0);
    let timestamps: [(&str, i64); 7] = [
        ("utc", start),
        ("start", start),
        ("utcend", end),
        ("end", end),
        ("lutc", now),
        ("now", now),
        ("timestamp", now),
    ];
    let format_date = |epoch: i64, format: &str| -> String {
        let Ok(at) = Timestamp::from_second(epoch) else {
            return format.to_owned();
        };
        let zoned = at.to_zoned_datetime(timezone.clone());
        static PARTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[YmdHMS]").unwrap());
        PARTS
            .replace_all(format, |m: &Captures| {
                let spec = match &m[0] {
                    "Y" => "%Y",
                    "m" => "%m",
                    "d" => "%d",
                    "H" => "%H",
                    "M" => "%M",
                    _ => "%S",
                };
                zoned.strftime(spec).to_string()
            })
            .into_owned()
    };

    static START_PARTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([YmdHMS])\}").unwrap());
    let template = START_PARTS.replace_all(template, |m: &Captures| format_date(start, &m[1]));

    static FORMATTED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\$?\{(utc|start|utcend|end|lutc|now|timestamp):([^}]*)\}").unwrap());
    let template = FORMATTED.replace_all(&template, |m: &Captures| {
        let epoch = timestamps
            .iter()
            .find(|(name, _)| *name == &m[1])
            .map_or(0, |(_, epoch)| *epoch);
        format_date(epoch, &m[2])
    });

    static DIVIDED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$?\{(duration|offset):(\d+)\}").unwrap());
    let template = DIVIDED.replace_all(&template, |m: &Captures| {
        let divider: i64 = m[2].parse().unwrap_or(0);
        if divider > 0 {
            let value = if &m[1] == "duration" { duration } else { offset };
            // `intdiv()` truncates toward zero
            (value / divider).to_string()
        } else {
            m[0].to_owned()
        }
    });

    // `strtr()`: longest tokens first, each position replaced once
    let mut replacements: Vec<(String, String)> = vec![
        ("{duration}".into(), duration.to_string()),
        ("${duration}".into(), duration.to_string()),
        ("{offset}".into(), offset.to_string()),
        ("${offset}".into(), offset.to_string()),
    ];
    for (token, value) in timestamps {
        replacements.push((format!("{{{token}}}"), value.to_string()));
        replacements.push((format!("${{{token}}}"), value.to_string()));
    }
    crate::support::strings::strtr(&template, &replacements)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_catchup_templates() {
        let tz = TimeZone::UTC;
        let start = 1_764_590_400; // 2025-12-01 12:00:00 UTC
        assert_eq!(
            apply_template(
                "http://h/x?s={utc}&e=${end}&d={duration:60}&t={Y}{m}{d}{H}{M}&f={utc:Y-m-d H:M}",
                start,
                3600,
                start + 600,
                &tz
            ),
            "http://h/x?s=1764590400&e=1764594000&d=60&t=202512011200&f=2025-12-01 12:00"
        );
        assert_eq!(
            xtream_codes_source("http://h:8080/live/u/p/1477.m3u8").as_deref(),
            Some("http://h:8080/timeshift/u/p/{duration:60}/{Y}-{m}-{d}:{H}-{M}/1477.m3u8")
        );
        assert_eq!(
            flussonic_source("http://h/151/mpegts?token=t", false).as_deref(),
            Some("http://h/151/timeshift_abs-${start}.ts?token=t")
        );
        assert_eq!(
            xtream_timeshift_url("http://h/live/u/p/9.ts", 30, "2025-12-01:12-00").as_deref(),
            Some("http://h/timeshift/u/p/30/2025-12-01:12-00/9.ts")
        );
    }

    #[test]
    fn a_timeshift_stamp_starts_on_its_minute() {
        let start = parse_stamp("2025-09-13:09-12", &TimeZone::UTC).map(|start| start.as_second());
        assert_eq!(start, Some(1_757_754_720));
    }
}
