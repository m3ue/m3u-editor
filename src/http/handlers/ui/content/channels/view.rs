//! A live channel's page (`ChannelResource::infolist()`, the panel's details slide-over): its
//! details, and the technical details its last probe captured, with Probe now.

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::Page;
use serde_json::{Map, Value, json};

use super::actions::probe_live;
use crate::http::handlers::ui::resource::list::since;
use crate::http::handlers::ui::resource::{Action, Icon, SummaryChip, SummaryFact, Tone};
use crate::media::logos::Logos;
use crate::models::{Channel, OutputCustomPlaylist, Playlist, User};
use crate::playlist::output::m3u::Environment;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as json_value, numbers, php_date_format};
use laravel::lang;

/// The channel's page.
#[derive(Page)]
#[page("channels/Show")]
pub struct Show {
    title: String,
    actions: Vec<Action>,
    logo: String,
    /// Its group, number, catchup and scrubber status, as chips under the title.
    chips: Vec<SummaryChip>,
    /// Its identifiers and last scrub.
    facts: Vec<SummaryFact>,
    /// The stream and proxy URLs, to copy.
    links: Vec<SummaryFact>,
    /// The last probe's headline stats, as tiles.
    technical: Vec<SummaryFact>,
    advanced: Vec<SummaryFact>,
    /// When it was last probed.
    probed: Option<String>,
    /// Why there are no technical details (never probed, failed or probing off).
    notice: Option<String>,
}

async fn find(user: &User, id: i64) -> laravel::Result<Channel> {
    Channel::query()
        .filter(Channel::user_id.eq(user.id))
        .filter(Channel::is_vod.eq(false))
        .filter(Channel::is_aio_failover_clone.eq(false))
        .filter(Channel::id.eq(id))
        .first()
        .await?
        .or_abort(404)
}

/// `linkedCatchupChannel()`: a catchup channel of the same user's with catchup of its own.
async fn linked_catchup(channel: &Channel) -> laravel::Result<Option<Channel>> {
    let Some(linked_id) = channel.catchup_channel_id.filter(|linked| *linked != channel.id) else {
        return Ok(None);
    };
    Ok(Channel::query()
        .filter(Channel::id.eq(linked_id))
        .first()
        .await?
        .filter(|linked| {
            linked.user_id == channel.user_id
                && !linked.is_vod.unwrap_or(false)
                && linked.catchup.as_deref().is_some_and(|catchup| !catchup.is_empty())
        }))
}

/// `catchupChannelLabel()`: its title, with its playlist's name.
async fn catchup_label(channel: &Channel) -> laravel::Result<String> {
    let title = channel
        .title_custom
        .clone()
        .filter(|title| !title.is_empty())
        .or_else(|| channel.title.clone())
        .unwrap_or_default();
    let playlist = match (channel.playlist_id, channel.custom_playlist_id) {
        (Some(id), _) => Playlist::query().find(id).await?.map(|playlist| playlist.name),
        (None, Some(id)) => OutputCustomPlaylist::query()
            .find(id)
            .await?
            .map(|playlist| playlist.name),
        _ => None,
    };
    Ok(format!(
        "{title} [{}]",
        playlist.unwrap_or_else(|| lang::get!("Unknown"))
    ))
}

/// `resolveTechnicalDetailsState()`.
fn probe_state(channel: &Channel) -> &'static str {
    if !channel.probe_enabled {
        "disabled"
    } else if channel.stream_stats_probed_at.is_none() {
        "never"
    } else if super::stats_empty(&channel.stream_stats) {
        "failed"
    } else {
        "ok"
    }
}

/// `getStreamStatsForDisplay()`: the compact (Emby-shaped) stats and the first video and audio
/// streams' advanced ones.
fn technical(channel: &Channel) -> (Vec<SummaryFact>, Vec<SummaryFact>) {
    let emby = crate::xtream::streams::emby_stream_stats(channel.stream_stats.as_ref()).unwrap_or(json!({}));
    let text = |value: Option<&Value>| {
        value
            .filter(|value| !value.is_null())
            .map(json_value::to_string)
            .filter(|value| !value.is_empty())
    };
    let kbps = |value: Option<&Value>| {
        value
            .filter(|value| !value.is_null())
            .map(|value| format!("{} kbps", numbers::number_format(json_value::float(value), 0)))
    };
    let mut compact = Vec::new();
    let push = |list: &mut Vec<SummaryFact>, label: &str, value: Option<String>| {
        if let Some(value) = value {
            list.push(SummaryFact::new(label, value));
        }
    };
    push(&mut compact, "Resolution", text(emby.get("resolution")));
    push(
        &mut compact,
        "Frame rate",
        text(emby.get("source_fps")).map(|fps| format!("{fps} fps")),
    );
    let codec = text(emby.get("video_codec")).map(|codec| match text(emby.get("video_profile")) {
        Some(profile) => format!("{codec} ({profile})"),
        None => codec,
    });
    push(&mut compact, "Video codec", codec);
    push(&mut compact, "Video bitrate", kbps(emby.get("ffmpeg_output_bitrate")));
    push(&mut compact, "Audio codec", text(emby.get("audio_codec")));
    push(&mut compact, "Audio channels", text(emby.get("audio_channels")));
    push(&mut compact, "Audio bitrate", kbps(emby.get("audio_bitrate")));
    push(&mut compact, "Audio language", text(emby.get("audio_language")));

    // The probe's streams: the first video and audio ones, and every one when there are more
    // than two
    let entries = crate::playlist::output::items(channel.stream_stats.as_ref());
    let mut video: Option<Value> = None;
    let mut audio: Option<Value> = None;
    let mut all = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let stream = entry.get("stream").unwrap_or(entry);
        let kind = text(stream.get("codec_type"));
        let parts: Vec<String> = [
            Some(format!(
                "#{}",
                text(stream.get("index")).unwrap_or_else(|| index.to_string())
            )),
            kind.clone(),
            text(stream.get("codec_name")),
            text(stream.get("tags").and_then(|tags| tags.get("language"))),
        ]
        .into_iter()
        .flatten()
        .collect();
        all.push(parts.join(" · "));
        match kind.as_deref() {
            Some("video") if video.is_none() => video = Some(stream.clone()),
            Some("audio") if audio.is_none() => audio = Some(stream.clone()),
            _ => {}
        }
    }
    let int = |stream: &Option<Value>, key: &str| {
        stream
            .as_ref()
            .and_then(|stream| stream.get(key))
            .filter(|value| !value.is_null())
            .map(|value| json_value::int(value).to_string())
    };
    let field = |stream: &Option<Value>, key: &str| text(stream.as_ref().and_then(|stream| stream.get(key)));
    let mut advanced = Vec::new();
    push(&mut advanced, "Codec long name", field(&video, "codec_long_name"));
    push(&mut advanced, "Level", int(&video, "level"));
    push(&mut advanced, "Bit depth", int(&video, "bits_per_raw_sample"));
    push(&mut advanced, "Ref frames", int(&video, "refs"));
    push(
        &mut advanced,
        "Display aspect ratio",
        field(&video, "display_aspect_ratio"),
    );
    push(&mut advanced, "Sample rate", int(&audio, "sample_rate"));
    if let Some(name) = field(&audio, "codec_long_name") {
        advanced.push(SummaryFact::new("Audio codec long name", name));
    }
    if all.len() > 2 {
        advanced.push(SummaryFact::new("All streams", all.join("\n")));
    }
    let tags = video
        .as_ref()
        .and_then(|video| video.get("tags"))
        .and_then(Value::as_object)
        .filter(|tags| !tags.is_empty())
        .map(|tags| {
            tags.iter()
                .map(|(key, value)| format!("{key}: {}", json_value::to_string(value)))
                .collect::<Vec<_>>()
                .join("\n")
        });
    push(&mut advanced, "Tags", tags);
    (compact, advanced)
}

pub async fn show(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let channel = find(&user, id).await?;
    let settings = GeneralSettings::load().await?;
    let environment = Environment::new(crate::http::base_url::root_url(&request), settings.clone());
    let logo = Logos {
        environment: &environment,
    }
    .channel_logo_url(&channel)
    .await?;
    let timezone = settings.timezone();
    let now = Timestamp::now();
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());

    let row = Map::from_iter([
        ("id".to_owned(), json!(channel.id)),
        ("url".to_owned(), json!(channel.url)),
        ("url_custom".to_owned(), json!(channel.url_custom)),
        ("is_vod".to_owned(), json!(channel.is_vod)),
        ("user_id".to_owned(), json!(channel.user_id)),
        ("playlist_id".to_owned(), json!(channel.playlist_id)),
        ("custom_playlist_id".to_owned(), json!(channel.custom_playlist_id)),
        ("container_extension".to_owned(), json!(channel.container_extension)),
    ]);
    let proxy_url = crate::xtream::channel_proxy_url(
        &settings,
        &timezone,
        app_time::to_second(app_time::now(&timezone)),
        &row,
    )
    .await?;
    let links = vec![
        SummaryFact::new("URL", channel.url.clone().unwrap_or_default()),
        SummaryFact::new("Proxy URL", proxy_url.unwrap_or_default()),
    ];

    let linked = linked_catchup(&channel).await?;
    let mut chips = Vec::new();
    if let Some(group) = channel.group.clone().filter(|group| !group.is_empty()) {
        chips.push(SummaryChip::new(group, Icon::Layers));
    }
    if let Some(number) = channel.channel {
        chips.push(SummaryChip::new(format!("#{number}"), Icon::Hash));
    }
    if channel.catchup.as_deref().is_some_and(|catchup| !catchup.is_empty()) || linked.is_some() {
        chips.push(SummaryChip::new(lang::get!("Catchup"), Icon::History).tone(Tone::Info));
    }
    match channel.last_scrubber_live {
        Some(true) => chips.push(SummaryChip::new(lang::get!("Live"), Icon::Signal).tone(Tone::Success)),
        Some(false) => chips.push(SummaryChip::new(lang::get!("Dead"), Icon::CircleX).tone(Tone::Danger)),
        None => {}
    }

    let mut facts = vec![
        SummaryFact::new("ID", channel.stream_id.clone().unwrap_or_else(|| "-".into())),
        SummaryFact::new("Name", channel.name.clone().unwrap_or_else(|| "-".into())),
        SummaryFact::new("Title", channel.title.clone().unwrap_or_else(|| "-".into())),
    ];
    if let Some(linked) = linked {
        facts.push(SummaryFact::new("Catchup from", catchup_label(&linked).await?));
    }
    facts.push(SummaryFact::new(
        "Last Scrubbed",
        match channel.last_scrubbed_at {
            Some(at) => format!(
                "{} ({})",
                php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format),
                since(at, now, &timezone)
            ),
            None => lang::get!("Never scrubbed"),
        },
    ));

    let state = probe_state(&channel);
    let (technical, advanced) = if state == "ok" {
        technical(&channel)
    } else {
        (Vec::new(), Vec::new())
    };
    let probed = channel.stream_stats_probed_at.map(|at| since(at, now, &timezone));
    let notice = match state {
        "never" => Some(lang::get!(
            "This channel hasn't been probed yet. Run a probe to capture stream details."
        )),
        "failed" => Some(format!(
            "{}{}",
            lang::get!("Last probe returned no data. The stream may have been unreachable."),
            channel
                .stream_stats_probed_at
                .map(|at| format!(" ({})", since(at, now, &timezone)))
                .unwrap_or_default()
        )),
        "disabled" => Some(lang::get!(
            "Probing is disabled for this channel. Enable it in the channel's edit form to allow probe data collection."
        )),
        _ => None,
    };

    let mut actions = vec![
        Action::visit("back", "Back", "/channels").icon(Icon::ArrowLeft),
        Action::visit("edit", "Edit", format!("/channels/{}/edit", channel.id))
            .icon(Icon::Pencil)
            .slide_over(),
    ];
    if channel.probe_enabled {
        let label = match state {
            "ok" => "Re-probe",
            "failed" => "Retry probe",
            _ => "Probe now",
        };
        actions.insert(
            1,
            Action::post("probe", label, format!("/channels/{}/probe", channel.id)).icon(Icon::RefreshCw),
        );
    }

    let title = channel
        .title_custom
        .clone()
        .filter(|title| !title.is_empty())
        .or_else(|| channel.title.clone())
        .or_else(|| channel.name.clone())
        .unwrap_or_default();
    Ok(Show {
        title,
        actions,
        logo,
        chips,
        facts,
        links,
        technical,
        advanced,
        probed,
        notice,
    }
    .render())
}

/// "Probe now" (`ProbeChannels::run(['ids' => [$record->id]])`).
pub async fn probe(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let channel = find(&user, id).await?;
    probe_live(Some(vec![channel.id])).await?;
    crate::http::handlers::ui::resource::toast(
        "success",
        "Probing started",
        Some(&lang::get!("You will be notified when complete.")),
    )?;
    Ok(Redirect::back())
}
