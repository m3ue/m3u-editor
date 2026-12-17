//! The token API's stream checks: `ChannelController::healthcheck()`,
//! `healthcheckByPlaylist()`, `checkAvailability()`, `batchCheckAvailability()` and
//! `stabilityTest()`. A failed request's `error` is the Rust HTTP client's message, where
//! PHP's is Guzzle's.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use laravel::db::{self, Builder, col};
use laravel::http::client::{self, reqwest};
use laravel::prelude::*;
use laravel::time::ToSpan;
use serde_json::{Map, Value, json};

use super::writes::{answer, refuse};
use super::{Call, Refused, forbidden, not_found, route_not_found, validated};
use crate::http::response::php_json;
use crate::playlist::output;
use crate::playlist::stream_probe::probe_stream_stats;
use crate::support::network_guard;

const AVAILABILITY_AGENT: &str = "Mozilla/5.0 (m3u-editor availability check)";
const STABILITY_AGENT: &str = "Mozilla/5.0 (m3u-editor stability test)";

/// The channel columns the checks read, `channel_id` first.
fn checked_channels() -> Builder {
    db::table("channels").select([
        "id",
        "user_id",
        "title",
        "title_custom",
        "name",
        "name_custom",
        "url",
        "url_custom",
        "stream_id",
        "stream_id_custom",
    ])
}

/// A checked channel's attributes.
struct Checked {
    id: i64,
    user_id: i64,
    title: Option<String>,
    title_custom: Option<String>,
    name: Option<String>,
    name_custom: Option<String>,
    url: Option<String>,
    stream_id: Option<String>,
}

impl db::FromRow for Checked {
    fn from_row(row: &db::Row) -> laravel::Result<Self> {
        let url_custom = row.try_get::<Option<String>>("url_custom")?;
        let stream_id_custom = row.try_get::<Option<String>>("stream_id_custom")?;
        Ok(Self {
            id: row.try_get("id")?,
            user_id: row.try_get("user_id")?,
            title: row.try_get("title")?,
            title_custom: row.try_get("title_custom")?,
            name: row.try_get("name")?,
            name_custom: row.try_get("name_custom")?,
            url: url_custom.or(row.try_get("url")?),
            stream_id: stream_id_custom.or(row.try_get("stream_id")?),
        })
    }
}

impl Checked {
    /// `$channel->title_custom ?? $channel->title`.
    fn display_title(&self) -> Option<&str> {
        self.title_custom.as_deref().or(self.title.as_deref())
    }

    fn display_name(&self) -> Option<&str> {
        self.name_custom.as_deref().or(self.name.as_deref())
    }

    /// The URL `Http::head()` takes: PHP throws a `TypeError` (a 500) on a missing one, and
    /// an empty one fails the request.
    fn head_url(&self) -> Result<&str, Refused> {
        match self.url.as_deref() {
            Some(url) => Ok(url),
            None => refuse(),
        }
    }

    /// ffprobe's stats, or `[]` when the URL must stay public and doesn't.
    async fn probe(&self, reach_private: bool) -> Value {
        if let (Some(url), false) = (self.url.as_deref(), reach_private)
            && let Err(message) = network_guard::check_stream_url(url, false).await
        {
            tracing::warn!(channel_id = self.id, "Not probing channel: {message}");
            return json!([]);
        }
        probe_stream_stats(
            self.url.as_deref(),
            "channel",
            self.title.as_deref().unwrap_or_default(),
            true,
            15,
        )
        .await
    }
}

/// `Channel::find($id)` (clones excluded), with the owner check the checks share.
async fn owned_channel(call: &Call<'_>, id: i64) -> laravel::Result<Result<Checked, Response>> {
    let Some(channel) = checked_channels()
        .filter(col("channels.id").eq(id))
        .filter(col("channels.is_aio_failover_clone").eq(false))
        .first::<Checked>()
        .await?
    else {
        return Ok(Err(not_found("Channel not found")));
    };
    if channel.user_id != call.user_id {
        return Ok(Err(forbidden("You do not have permission to access this channel")));
    }
    Ok(Ok(channel))
}

/// Whether the caller's checks may reach private addresses (`stream_checks_reach_private`).
async fn reach_private(call: &Call<'_>) -> bool {
    network_guard::stream_checks_reach_private(Some(call.user_id)).await
}

/// `Http::timeout(5)->withHeaders(['User-Agent' => …])->head($url)`: the final status, or the
/// failure's message. Guzzle follows 5 redirects and throws on the next one. A check that must
/// stay public has each hop held to the guard.
async fn head(url: &str, user_agent: &str, reach_private: bool) -> Result<u16, String> {
    if !reach_private {
        return match network_guard::head(url, user_agent, 5.seconds(), 5).await {
            network_guard::Head::Status(status) => Ok(status),
            network_guard::Head::TooManyRedirects(_) => Err("Will not follow more than 5 redirects".into()),
            network_guard::Head::Refused(message) => Err(message),
            network_guard::Head::Failed(error) => Err(error.to_string()),
        };
    }
    let exceeded = Arc::new(AtomicBool::new(false));
    let flag = exceeded.clone();
    let request = client::head(url)
        .header("User-Agent", user_agent)
        .timeout(5.seconds())
        .configure_transport(move |transport| {
            let flag = flag.clone();
            transport.redirect(reqwest::redirect::Policy::custom(move |attempt| {
                if attempt.previous().len() > 5 {
                    flag.store(true, Ordering::Relaxed);
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            }))
        });
    match request.send().await {
        Ok(_) if exceeded.load(Ordering::Relaxed) => Err("Will not follow more than 5 redirects".into()),
        Ok(response) => Ok(response.status().as_u16()),
        Err(error) => Err(error.to_string()),
    }
}

/// `round((microtime(true) - $start) * 1000)`: whole milliseconds, as a float.
fn elapsed_ms(start: Instant) -> f64 {
    (start.elapsed().as_secs_f64() * 1000.0).round()
}

/// `ChannelController::healthcheck()`.
pub(super) async fn health(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    let channel = match owned_channel(call, id).await? {
        Ok(channel) => channel,
        Err(response) => return Ok(response),
    };
    let reach_private = reach_private(call).await;
    Ok(php_json(
        200,
        &json!({
            "success": true,
            "data": {
                "channel_id": channel.id,
                "title": channel.display_title(),
                "name": channel.display_name(),
                "url": channel.url,
                "stream_stats": channel.probe(reach_private).await,
            },
        }),
    ))
}

/// `ChannelController::healthcheckByPlaylist()`.
pub(super) async fn health_search(call: &Call<'_>, uuid: &str, search: &str) -> laravel::Result<Response> {
    // The editor routes on the decoded path, where an encoded slash splits the segment
    if call.request.uri().path().to_ascii_lowercase().contains("%2f") {
        return Ok(route_not_found(call.request));
    }
    let Some(playlist) = output::resolve(uuid).await? else {
        return Ok(not_found("Playlist not found"));
    };
    if playlist.user_id != call.user_id {
        return Ok(forbidden("You do not have permission to access this playlist"));
    }

    // `like`: the Postgres grammar casts the column to text, and compares case
    let pattern = format!("%{search}%");
    let matches = db::any(
        [
            "title",
            "title_custom",
            "name",
            "name_custom",
            "stream_id",
            "stream_id_custom",
        ]
        .map(|column| col(column).like_case_sensitive(pattern.clone())),
    );
    let channels = checked_channels()
        .filter(col("user_id").eq(call.user_id))
        // The playlist's `channels()` relation, which reaches a custom, merged or alias
        // playlist's channels
        .filter(col("id").is_in(output::channels::related(&playlist).await?.select(["channels.id"])))
        .filter(matches)
        .filter(col("channels.is_aio_failover_clone").eq(false))
        .get::<Checked>()
        .await?;

    let reach_private = reach_private(call).await;
    let mut results = Vec::new();
    for channel in channels {
        results.push(json!({
            "channel_id": channel.id,
            "title": channel.display_title(),
            "name": channel.display_name(),
            "url": channel.url,
            "stream_id": channel.stream_id,
            "stream_stats": channel.probe(reach_private).await,
        }));
    }
    Ok(php_json(
        200,
        &json!({
            "success": true,
            "data": results,
            "meta": {
                "total": results.len(),
                "search": search,
                "playlist_uuid": uuid,
            },
        }),
    ))
}

/// One channel's availability, as `checkAvailability()` and `batchCheckAvailability()`
/// report it: online for a 2xx or 3xx answer to a HEAD request.
async fn availability_of(channel: &Checked, reach_private: bool) -> Result<(bool, Value), Refused> {
    let url = channel.head_url()?;
    let start = Instant::now();
    let mut result = Map::new();
    result.insert("channel_id".into(), json!(channel.id));
    result.insert("title".into(), json!(channel.display_title()));
    result.insert("url".into(), json!(url));
    let available = match head(url, AVAILABILITY_AGENT, reach_private).await {
        Ok(status) => {
            let available = (200..400).contains(&status);
            result.insert("available".into(), json!(available));
            result.insert("status".into(), json!(if available { "online" } else { "offline" }));
            result.insert("response_time_ms".into(), json!(elapsed_ms(start)));
            result.insert("http_status".into(), json!(status));
            available
        }
        Err(error) => {
            result.insert("available".into(), json!(false));
            result.insert("status".into(), json!("offline"));
            result.insert("response_time_ms".into(), json!(elapsed_ms(start)));
            result.insert("error".into(), json!(error));
            false
        }
    };
    Ok((available, Value::Object(result)))
}

/// `ChannelController::checkAvailability()`.
pub(super) async fn availability(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    let result = async {
        let channel = match owned_channel(call, id).await? {
            Ok(channel) => channel,
            Err(response) => return Ok(response),
        };
        let (_, data) = availability_of(&channel, reach_private(call).await).await?;
        Ok(php_json(200, &json!({ "success": true, "data": data })))
    }
    .await;
    answer(call, result)
}

/// `ChannelController::batchCheckAvailability()`.
pub(super) async fn batch_availability(call: &Call<'_>) -> laravel::Result<Response> {
    answer(call, batch_availability_response(call).await)
}

async fn batch_availability_response(call: &Call<'_>) -> Result<Response, Refused> {
    let input = validated!(
        call,
        &[
            ("channel_ids", "required|array|min:1|max:50"),
            ("channel_ids.*", "integer|exists:channels"),
        ]
    );
    let Some(Value::Array(items)) = input.get("channel_ids") else {
        return refuse();
    };
    let ids = items
        .iter()
        .map(|item| item.as_i64().ok_or(Refused::Editor))
        .collect::<Result<Vec<_>, _>>()?;

    let channels = checked_channels()
        .filter(col("id").is_in(ids.clone()))
        .filter(col("user_id").eq(call.user_id))
        .filter(col("channels.is_aio_failover_clone").eq(false))
        .get::<Checked>()
        .await?;
    for channel in &channels {
        channel.head_url()?;
    }

    let reach_private = reach_private(call).await;
    let (mut online, mut offline) = (0, 0);
    let mut results = Vec::new();
    for channel in &channels {
        let (available, result) = availability_of(channel, reach_private).await?;
        if available {
            online += 1;
        } else {
            offline += 1;
        }
        results.push(result);
    }
    Ok(php_json(
        200,
        &json!({
            "success": true,
            "data": {
                "total_checked": results.len(),
                "online": online,
                "offline": offline,
                "channels": results,
            },
        }),
    ))
}

/// A validated `sometimes|integer|min:$min|max:$max`, or its default.
fn ranged(input: &Map<String, Value>, key: &str, min: i64, max: i64, default: i64) -> Result<i64, Refused> {
    match input.get(key) {
        None => Ok(default),
        Some(value) => match value.as_i64() {
            Some(number) if (min..=max).contains(&number) => Ok(number),
            _ => refuse(),
        },
    }
}

/// `ChannelController::stabilityTest()`.
pub(super) async fn stability(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    answer(call, stability_response(call, id).await)
}

async fn stability_response(call: &Call<'_>, id: i64) -> Result<Response, Refused> {
    let channel = match owned_channel(call, id).await? {
        Ok(channel) => channel,
        Err(response) => return Ok(response),
    };
    let input = &validated!(
        call,
        &[
            ("duration", "sometimes|integer|min:1|max:30"),
            ("checks", "sometimes|integer|min:1|max:10"),
            ("pause_between", "sometimes|integer|min:0|max:10"),
        ]
    );
    let duration = ranged(input, "duration", 1, 30, 5)?;
    let checks = ranged(input, "checks", 1, 10, 3)?;
    let pause = ranged(input, "pause_between", 0, 10, 1)?;
    let url = channel.head_url()?;

    let connect_start = Instant::now();
    let reach_private = reach_private(call).await;
    if let Err(error) = head(url, STABILITY_AGENT, reach_private).await {
        return Ok(php_json(
            200,
            &json!({
                "success": true,
                "data": {
                    "channel_id": channel.id,
                    "title": channel.display_title(),
                    "url": url,
                    "live": false,
                    "reason": "connection_failed",
                    "error": error,
                },
            }),
        ));
    }
    let connect_time = elapsed_ms(connect_start);

    let test_start = Instant::now();
    let mut frame_counts: Vec<i64> = Vec::new();
    let (mut passed, mut failed) = (0, 0);
    for check in 0..checks {
        match count_frames(url, duration).await {
            Some(frames) if frames > 0 => {
                frame_counts.push(frames);
                passed += 1;
            }
            _ => failed += 1,
        }
        if check < checks - 1 {
            laravel::task::sleep(Duration::from_secs(pause as u64)).await;
        }
    }
    let total_duration = elapsed_ms(test_start);
    // `round(array_sum / count, 1)`, or the int 0 without counts
    let average = if frame_counts.is_empty() {
        json!(0)
    } else {
        let mean = frame_counts.iter().sum::<i64>() as f64 / frame_counts.len() as f64;
        json!((mean * 10.0).round() / 10.0)
    };
    let live = passed > 0;
    let stable = failed == 0;
    let quality = match (live, stable) {
        (false, _) => "offline",
        (true, true) => "online",
        (true, false) => "unstable",
    };
    Ok(php_json(
        200,
        &json!({
            "success": true,
            "data": {
                "channel_id": channel.id,
                "title": channel.display_title(),
                "url": url,
                "live": live,
                "stable": stable,
                "quality": quality,
                "connect_time_ms": connect_time,
                "checks_passed": passed,
                "checks_failed": failed,
                "frame_counts": frame_counts,
                "avg_frames_per_check": average,
                "total_test_duration_ms": total_duration,
            },
        }),
    ))
}

/// One stability check: the video frames ffprobe reads in `duration` seconds (the first line
/// of its output that is all digits), `None` when it prints none, times out or can't run.
async fn count_frames(url: &str, duration: i64) -> Option<i64> {
    let interval = format!("%+{duration}");
    let child = tokio::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-rw_timeout",
            "5000000",
            "-user_agent",
            STABILITY_AGENT,
            "-read_intervals",
            &interval,
            "-select_streams",
            "v:0",
            "-count_frames",
            "-show_entries",
            "stream=nb_read_frames",
            "-of",
            "default=nw=1:nk=1",
            url,
        ])
        .kill_on_drop(true)
        .output();
    let output = laravel::task::timeout(Duration::from_secs(duration as u64 + 10), child)
        .await
        .ok()?
        .ok()?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && line.bytes().all(|byte| byte.is_ascii_digit()))
        // `(int) $line` saturates
        .map(|line| line.parse().unwrap_or(i64::MAX))
}
