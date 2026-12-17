//! The editor's `AioStreamsCandidateService`, its automatic resolution half: an AIOStreams
//! movie (a custom VOD Channel) or episode resolved to its best streams, the first stored as
//! the item's own proxied URL and the rest as hidden failover clones in order. A manual pick
//! (`aiostreams.manual_keys`) is re-matched first, so a link refresh keeps the user's streams.
//! Its manual half is here too: the picker's candidates (`loadManualCandidates()`), the pick
//! applied (`applyManualSelection()`) and the profile tester's dry run (`previewRules()`).

use laravel::model::{create, update};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use crate::media::aiostreams::AioStreams;
use crate::media::aiostreams_quality::{self as quality, Candidate, Rules};
use crate::models::{AioStreamsMatchProfile, Channel, ChannelFailover, Episode, EpisodeFailover, Series};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, hash, json as php};
use crate::xtream::features::Integration;

/// An AIOStreams-backed item.
#[derive(Debug, Clone)]
#[expect(clippy::large_enum_variant, reason = "one item is built per resolve")]
pub enum Item {
    Movie(Channel),
    Episode { episode: Episode, series: Series },
}

impl Item {
    /// `manualCacheKey()`: where the picker parks the fetched streams until the pick is applied.
    fn manual_cache_key(&self) -> String {
        let (kind, id) = match self {
            Self::Movie(channel) => ("channel", channel.id),
            Self::Episode { episode, .. } => ("episode", episode.id),
        };
        format!(
            "aiostreams-manual-candidates:{}:{kind}:{id}",
            self.user_id().map(|id| id.to_string()).unwrap_or_default()
        )
    }

    fn user_id(&self) -> Option<i64> {
        match self {
            Self::Movie(channel) => channel.user_id,
            Self::Episode { episode, .. } => episode.user_id,
        }
    }

    fn integration_id(&self) -> Option<i64> {
        match self {
            Self::Movie(channel) => channel.aio_integration_id,
            Self::Episode { series, .. } => series.aio_integration_id,
        }
    }

    /// The JSON bag the AIOStreams data lives in (`movie_data`, or the episode's `info`).
    fn data(&self) -> Option<&Value> {
        match self {
            Self::Movie(channel) => channel.movie_data.as_ref(),
            Self::Episode { episode, .. } => episode.info.as_ref(),
        }
    }
}

/// One resolution's lookups: the integration, the settings and the clock.
pub struct Resolver {
    pub integration: Integration,
    settings: GeneralSettings,
    timezone: TimeZone,
}

impl Resolver {
    pub fn new(integration: Integration, settings: GeneralSettings) -> Self {
        let timezone = settings.timezone();
        Self {
            integration,
            settings,
            timezone,
        }
    }

    fn now(&self) -> Timestamp {
        app_time::now(&self.timezone)
    }

    /// `AIOStreamsService::fetchStreams()` for the item: `None` when the request failed.
    pub async fn fetch_streams(&self, item: &Item) -> Option<Vec<Value>> {
        let service = AioStreams::new(&self.integration, &self.settings, app_time::instant());
        let (kind, id) = match item {
            Item::Movie(channel) => (
                channel.aio_type.clone().unwrap_or_else(|| "movie".into()),
                channel.aio_item_id.clone().unwrap_or_default(),
            ),
            Item::Episode { episode, .. } => ("series".into(), episode.aio_item_id.clone().unwrap_or_default()),
        };
        service
            .fetch_streams(&kind, &id)
            .await
            .map(|result| quality::streams_of(&result))
    }

    /// `profileFor()` then `getRules()`: the item's own override, else the integration's
    /// default for its kind, scoped to the owner. No profile means the built-in ranking.
    async fn rules_for(&self, item: &Item) -> laravel::Result<Value> {
        let profile_ids = match item {
            Item::Movie(channel) => [
                channel.aio_match_profile_id,
                self.integration.aiostreams_movie_profile_id,
            ],
            Item::Episode { series, .. } => [
                series.aio_match_profile_id,
                self.integration.aiostreams_series_profile_id,
            ],
        };
        for profile_id in profile_ids.into_iter().flatten().filter(|id| *id != 0) {
            let Some(user_id) = item.user_id() else {
                continue;
            };
            let profile = AioStreamsMatchProfile::query()
                .filter(AioStreamsMatchProfile::user_id.eq(user_id) & AioStreamsMatchProfile::id.eq(profile_id))
                .first()
                .await?;
            if let Some(profile) = profile {
                return Ok(profile
                    .rules
                    .filter(|rules| !rules.is_null())
                    .unwrap_or_else(quality::no_rules));
            }
        }
        Ok(quality::no_rules())
    }

    /// `maxCandidates()`: the profile's own depth, else the global setting.
    fn max_candidates(&self, rules: &Value) -> usize {
        if let Some(max) = rules
            .get("max_candidates")
            .filter(|max| php::is_numeric(max) && php::int(max) > 0)
        {
            return php::int(max) as usize;
        }
        self.settings
            .value("aiostreams_max_failover_candidates")
            .filter(|max| !max.is_null())
            .map_or(3, |max| php::int(max).max(0) as usize)
    }

    /// `selectForAutomaticResolution()`: the manual pick re-matched (in the user's order) when
    /// any of it is still offered, else the top of the profile's ranking. The candidates (empty
    /// means nothing acceptable), the manual keys to keep, and the failover depth.
    pub async fn select(&self, item: &Item, streams: &[Value]) -> laravel::Result<Selection> {
        let rules = self.rules_for(item).await?;
        let max = self.max_candidates(&rules);
        let manual_keys = manual_keys(item);
        if !manual_keys.is_empty() {
            let matched = select_by_keys(
                quality::rank(streams, &Rules::normalize(&quality::no_rules())),
                &manual_keys,
            );
            if !matched.is_empty() {
                return Ok(Selection {
                    candidates: matched,
                    manual_keys: Some(manual_keys),
                    max,
                });
            }
        }

        // `rankByRules()`: when the filters rule everything out, either the best available
        // stream (the ordering preferences still apply) or nothing
        let normalized = Rules::normalize(&rules);
        let mut ranked = quality::rank(streams, &normalized);
        let best_available = rules
            .get("when_no_match")
            .filter(|value| !value.is_null())
            .is_none_or(|value| php::to_string(value) == "best_available");
        if ranked.is_empty() && !streams.is_empty() && best_available {
            ranked = quality::rank(streams, &normalized.ordering_only());
        }
        ranked.truncate(max.max(1));
        Ok(Selection {
            candidates: ranked,
            manual_keys: None,
            max,
        })
    }

    /// `markFailed()`: no usable stream yet. Always moves `updated_at`, the hourly
    /// pending-candidates sweep's retry order.
    pub async fn mark_failed(&self, item: &Item) -> laravel::Result<()> {
        let now = Some(self.now());
        match item {
            Item::Movie(channel) => {
                update!(Channel::query().filter(Channel::id.eq(channel.id)) {
                    aio_resolution_status: Some("failed".to_owned()),
                    updated_at: now,
                })
                .await?;
            }
            Item::Episode { episode, .. } => {
                update!(Episode::query().filter(Episode::id.eq(episode.id)) {
                    aio_resolution_status: Some("failed".to_owned()),
                    updated_at: now,
                })
                .await?;
            }
        }
        Ok(())
    }

    /// `apply()`: the first candidate as the item's own (proxied) stream, the rest as hidden
    /// failover clones in order, replacing the previous chain.
    pub async fn apply(&self, item: &Item, selection: &Selection) -> laravel::Result<()> {
        let Some(primary) = selection.candidates.first() else {
            return Ok(());
        };
        let Some(integration_id) = item.integration_id() else {
            return Ok(());
        };
        // `resolutionStatus()`: a manual pick is exactly what was asked for; an automatic
        // one is partial when fewer candidates than the failover depth were available
        let status = if selection.manual_keys.as_ref().is_some_and(|keys| !keys.is_empty())
            || selection.candidates.len() >= selection.max
        {
            "resolved"
        } else {
            "partial"
        };
        let aiostreams = aiostreams_data(selection);
        let base_url = crate::media::server_sync::proxy_base_url(&self.settings);
        let url = |kind: &str, id: i64| {
            crate::xtream::aiostreams::media_proxy_url(&base_url, integration_id, kind, &id.to_string())
        };
        let now = self.now();

        match item {
            Item::Movie(channel) => {
                // Re-read first: the stream fetch took seconds, and the row may have changed
                let Some(channel) = Channel::query().filter(Channel::id.eq(channel.id)).first().await? else {
                    return Ok(());
                };
                clear_channel_failovers(channel.id).await?;
                let movie_data = with_aiostreams(channel.movie_data.clone(), aiostreams);
                update!(Channel::query().filter(Channel::id.eq(channel.id)) {
                    url: Some(url("channel", channel.id)),
                    container_extension: primary.parsed.container.clone().or(channel.container_extension.clone()),
                    movie_data: Some(movie_data),
                    aio_resolution_status: Some(status.to_owned()),
                    aio_last_resolved_at: Some(now),
                    updated_at: Some(now),
                })
                .await?;

                for (index, candidate) in selection.candidates.iter().enumerate().skip(1) {
                    // A lightweight sibling only there so the failover has a row to point at;
                    // the clone scope hides it everywhere channels are listed
                    let group_internal = format!("{}-aio-{index}", channel.group_internal.clone().unwrap_or_default())
                        .trim_matches('-')
                        .to_owned();
                    let clone = create!(Channel {
                        user_id: channel.user_id,
                        playlist_id: channel.playlist_id,
                        name: channel.name.clone(),
                        title: channel.title.clone(),
                        group_internal: Some(group_internal),
                        is_custom: Some(true),
                        is_vod: Some(channel.is_vod.unwrap_or(false)),
                        is_aio_failover_clone: true,
                        // The columns' defaults, as the editor's insert leaves them
                        enabled: Some(false),
                        new: Some(false),
                        logo_type: Some("channel".to_owned()),
                        can_merge: Some(true),
                        epg_map_enabled: true,
                        probe_enabled: true,
                        movie_data: Some(json!({"aiostreams": {"resolved_url": candidate.stream.get("url").cloned().unwrap_or(Value::Null)}})),
                        container_extension: candidate.parsed.container.clone(),
                        aio_integration_id: channel.aio_integration_id,
                        aio_item_id: channel.aio_item_id.clone(),
                        aio_type: channel.aio_type.clone(),
                        aio_resolution_status: Some("resolved".to_owned()),
                        aio_last_resolved_at: Some(now),
                        created_at: Some(now),
                        updated_at: Some(now),
                    })
                    .await?;
                    update!(Channel::query().filter(Channel::id.eq(clone.id)) {
                        url: Some(url("channel", clone.id)),
                    })
                    .await?;
                    create!(ChannelFailover {
                        user_id: channel.user_id.unwrap_or_default(),
                        channel_id: channel.id,
                        channel_failover_id: clone.id,
                        sort: Some(index as i32),
                        metadata: Some(candidate.parsed.to_value()),
                        created_at: Some(now),
                        updated_at: Some(now),
                    })
                    .await?;
                }
            }
            Item::Episode { episode, .. } => {
                let Some(episode) = Episode::query().filter(Episode::id.eq(episode.id)).first().await? else {
                    return Ok(());
                };
                clear_episode_failovers(episode.id).await?;
                let info = with_aiostreams(episode.info.clone(), aiostreams);
                update!(Episode::query().filter(Episode::id.eq(episode.id)) {
                    url: Some(url("episode", episode.id)),
                    container_extension: primary.parsed.container.clone().or(episode.container_extension.clone()),
                    info: Some(info),
                    // An episode disabled at creation for being unaired is playable now
                    enabled: true,
                    aio_resolution_status: Some(status.to_owned()),
                    aio_last_resolved_at: Some(now),
                    updated_at: Some(now),
                })
                .await?;

                for (index, candidate) in selection.candidates.iter().enumerate().skip(1) {
                    let clone = create!(Episode {
                        user_id: episode.user_id,
                        playlist_id: episode.playlist_id,
                        series_id: episode.series_id,
                        season_id: episode.season_id,
                        title: episode.title.clone(),
                        episode_num: episode.episode_num,
                        season: episode.season,
                        import_batch_no: crate::support::strings::ordered_uuid(app_time::instant()),
                        is_custom: true,
                        is_aio_failover_clone: true,
                        info: Some(json!({"aiostreams": {"resolved_url": candidate.stream.get("url").cloned().unwrap_or(Value::Null)}})),
                        container_extension: candidate.parsed.container.clone(),
                        aio_item_id: episode.aio_item_id.clone(),
                        aio_resolution_status: Some("resolved".to_owned()),
                        aio_last_resolved_at: Some(now),
                        created_at: Some(now),
                        updated_at: Some(now),
                    })
                    .await?;
                    update!(Episode::query().filter(Episode::id.eq(clone.id)) {
                        url: Some(url("episode", clone.id)),
                    })
                    .await?;
                    create!(EpisodeFailover {
                        user_id: episode.user_id.unwrap_or_default(),
                        episode_id: episode.id,
                        episode_failover_id: clone.id,
                        sort: Some(index as i32),
                        metadata: Some(candidate.parsed.to_value()),
                        created_at: Some(now),
                        updated_at: Some(now),
                    })
                    .await?;
                }
            }
        }
        Ok(())
    }
}

/// The picker keeps the fetched streams this long (`MANUAL_CACHE_MINUTES`).
const MANUAL_CACHE_MINUTES: i64 = 30;

/// A stream as the manual picker and the profile tester list it (`candidateRow()`).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct CandidateRow {
    pub key: String,
    pub name: String,
    /// The addon's own description (multi-line).
    pub details: String,
    pub tags: String,
    /// Why the title's profile would skip it.
    pub excluded: Option<String>,
    /// Picked (the manual picker), in the list's order.
    pub selected: bool,
    /// What the profile would make of it (the profile tester): primary, a failover, a
    /// lower-ranked match or excluded.
    pub outcome: Option<String>,
}

fn candidate_row(explained: &quality::Explained) -> CandidateRow {
    let stream = &explained.candidate.stream;
    let name = match stream.get("name").filter(|name| !name.is_null()) {
        Some(name) => php::to_string(name),
        None => crate::support::lang::get("Unknown source"),
    };
    let name = quality::normalize_text(&name)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let details = stream
        .get("description")
        .filter(|value| !value.is_null())
        .or_else(|| stream.get("title").filter(|value| !value.is_null()))
        .map(php::to_string)
        .unwrap_or_default();
    CandidateRow {
        key: stream_key(stream),
        name,
        details,
        tags: quality::describe(&explained.candidate.parsed),
        excluded: explained.excluded.clone(),
        selected: false,
        outcome: None,
    }
}

impl Resolver {
    /// `loadManualCandidates()`: the item's current streams for the picker, parked for
    /// `apply_manual_selection()`. The current pick (manual, else what the matcher would take)
    /// comes first in its order and picked; every other stream follows, with why the item's
    /// profile would skip it. Empty when there are no streams.
    pub async fn load_manual_candidates(&self, item: &Item) -> laravel::Result<Vec<CandidateRow>> {
        let streams = self.fetch_streams(item).await.unwrap_or_default();
        let rules = Rules::normalize(&self.rules_for(item).await?);
        let explained = quality::explain(&streams, &rules);
        let parked: Vec<Value> = explained.iter().map(|item| item.candidate.stream.clone()).collect();
        laravel::cache::put(
            &item.manual_cache_key(),
            Value::Array(parked),
            laravel::time::ToSpan::minutes(MANUAL_CACHE_MINUTES),
        )
        .await?;

        let mut current = manual_keys(item);
        if current.is_empty() {
            current = self
                .select(item, &streams)
                .await?
                .candidates
                .iter()
                .map(|candidate| stream_key(&candidate.stream))
                .collect();
        }
        let mut picked: Vec<CandidateRow> = Vec::new();
        let mut rest: Vec<CandidateRow> = Vec::new();
        for explained in &explained {
            let row = candidate_row(explained);
            if current.contains(&row.key) {
                if !picked.iter().any(|existing| existing.key == row.key) {
                    picked.push(CandidateRow { selected: true, ..row });
                }
            } else {
                rest.push(row);
            }
        }
        // The current pick in its own order
        picked.sort_by_key(|row| current.iter().position(|key| *key == row.key).unwrap_or(usize::MAX));
        Ok(picked.into_iter().chain(rest).collect())
    }

    /// `applyManualSelection()`: the picked streams (in the user's order) from the parked list,
    /// stored as a manual pick. How many were stored: 0 when the list expired or none matched.
    pub async fn apply_manual_selection(&self, item: &Item, ordered_keys: &[String]) -> laravel::Result<usize> {
        let key = item.manual_cache_key();
        let Some(Value::Array(streams)) = laravel::cache::get::<Value>(&key).await? else {
            return Ok(0);
        };
        let parsed: Vec<Candidate> = streams
            .iter()
            .filter(|stream| stream.is_object())
            .map(|stream| Candidate {
                parsed: quality::parse(stream),
                stream: stream.clone(),
            })
            .collect();
        let selected = select_by_keys(parsed, ordered_keys);
        if selected.is_empty() {
            return Ok(0);
        }
        let keys: Vec<String> = selected.iter().map(|candidate| stream_key(&candidate.stream)).collect();
        let count = selected.len();
        let rules = self.rules_for(item).await?;
        self.apply(
            item,
            &Selection {
                candidates: selected,
                manual_keys: Some(keys),
                max: self.max_candidates(&rules),
            },
        )
        .await?;
        laravel::cache::forget(&key).await?;
        Ok(count)
    }

    /// `previewRules()`: a profile's rules tried on the item's current streams (the profile
    /// tester): every stream in rank order, marked as the primary, a failover, a lower-ranked
    /// match or excluded (with the reason).
    pub async fn preview_rules(&self, item: &Item, rules: &Value) -> laravel::Result<Vec<CandidateRow>> {
        let streams = self.fetch_streams(item).await.unwrap_or_default();
        let explained = quality::explain(&streams, &Rules::normalize(rules));
        let max = self.max_candidates(rules);
        let mut allowed = 0usize;
        Ok(explained
            .iter()
            .map(|candidate| {
                let outcome = match &candidate.excluded {
                    Some(reason) => crate::support::lang::trans("Excluded: :reason", &[("reason", reason)]),
                    None if allowed == 0 => crate::support::lang::get("Primary"),
                    None if allowed < max => {
                        crate::support::lang::trans("Failover :number", &[("number", &allowed.to_string())])
                    }
                    None => crate::support::lang::get("Not selected"),
                };
                if candidate.excluded.is_none() {
                    allowed += 1;
                }
                CandidateRow {
                    outcome: Some(outcome),
                    ..candidate_row(candidate)
                }
            })
            .collect())
    }
}

/// What `select()` picked.
#[derive(Debug, Clone)]
pub struct Selection {
    pub candidates: Vec<Candidate>,
    /// The manual pick to keep remembering, or `None` for an automatic one.
    pub manual_keys: Option<Vec<String>>,
    /// The failover depth (`maxCandidates()`).
    pub max: usize,
}

/// `streamKey()`: a stream's identity across fetches: the release filename (plus size), else
/// the torrent hash and file index, the URL, then the display text.
pub fn stream_key(stream: &Value) -> String {
    let hints = stream.get("behaviorHints").cloned().unwrap_or(Value::Null);
    let text = |value: Option<&Value>| {
        value
            .filter(|value| !value.is_null())
            .map(php::to_string)
            .unwrap_or_default()
    };
    let filled = |value: Option<&Value>| value.is_some_and(php::truthy);
    let identity = if filled(hints.get("filename")) {
        format!("file:{}|{}", text(hints.get("filename")), text(hints.get("videoSize")))
    } else if filled(stream.get("infoHash")) {
        format!("hash:{}|{}", text(stream.get("infoHash")), text(stream.get("fileIdx")))
    } else if filled(stream.get("url")) {
        format!("url:{}", text(stream.get("url")))
    } else {
        let details = stream
            .get("title")
            .filter(|title| !title.is_null())
            .or_else(|| stream.get("description"));
        format!("text:{}|{}", text(stream.get("name")), text(details))
    };
    hash::sha1(&identity)
}

/// `manualKeys()`.
pub fn manual_keys(item: &Item) -> Vec<String> {
    let keys = item.data().and_then(|data| data.pointer("/aiostreams/manual_keys"));
    let values: Vec<&Value> = match keys {
        Some(Value::Array(keys)) => keys.iter().collect(),
        Some(Value::Object(keys)) => keys.values().collect(),
        // `(array) $scalar`
        Some(Value::Null) | None => Vec::new(),
        Some(other) => vec![other],
    };
    values
        .into_iter()
        .filter_map(|key| key.as_str().map(str::to_owned))
        .collect()
}

/// `selectByKeys()`: the ranked candidates for the keys, in the keys' order.
fn select_by_keys(ranked: Vec<Candidate>, keys: &[String]) -> Vec<Candidate> {
    let mut by_key: Vec<(String, Candidate)> = Vec::new();
    for candidate in ranked {
        let key = stream_key(&candidate.stream);
        if !by_key.iter().any(|(existing, _)| *existing == key) {
            by_key.push((key, candidate));
        }
    }
    let mut seen: Vec<&String> = Vec::new();
    let mut selected = Vec::new();
    for key in keys {
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        if let Some((_, candidate)) = by_key.iter().find(|(existing, _)| existing == key) {
            selected.push(candidate.clone());
        }
    }
    selected
}

/// `aiostreamsData()`: the stored candidates, the URL the proxy streams (never served), and
/// the manual pick.
fn aiostreams_data(selection: &Selection) -> Value {
    let mut data = Map::new();
    data.insert(
        "candidates".into(),
        Value::Array(
            selection
                .candidates
                .iter()
                .map(|candidate| candidate.parsed.to_value())
                .collect(),
        ),
    );
    data.insert(
        "resolved_url".into(),
        selection
            .candidates
            .first()
            .and_then(|candidate| candidate.stream.get("url").cloned())
            .unwrap_or(Value::Null),
    );
    if let Some(keys) = selection.manual_keys.as_ref().filter(|keys| !keys.is_empty()) {
        data.insert("manual_keys".into(), json!(keys));
    }
    Value::Object(data)
}

/// `$data['aiostreams'] = ...` on a JSON bag (`?? []`).
fn with_aiostreams(data: Option<Value>, aiostreams: Value) -> Value {
    let mut data = match data {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    data.insert("aiostreams".into(), aiostreams);
    Value::Object(data)
}

/// `clearChannelFailovers()`: the previous chain's links and the clone rows they point at.
async fn clear_channel_failovers(channel_id: i64) -> laravel::Result<()> {
    let clone_ids: Vec<i64> = ChannelFailover::query()
        .filter(ChannelFailover::channel_id.eq(channel_id))
        .pluck(ChannelFailover::channel_failover_id)
        .await?;
    ChannelFailover::query()
        .filter(ChannelFailover::channel_id.eq(channel_id))
        .delete()
        .await?;
    if !clone_ids.is_empty() {
        Channel::query()
            .filter(
                Channel::id.is_in(clone_ids) & Channel::is_custom.eq(true) & Channel::aio_integration_id.is_not_null(),
            )
            .delete()
            .await?;
    }
    Ok(())
}

async fn clear_episode_failovers(episode_id: i64) -> laravel::Result<()> {
    let clone_ids: Vec<i64> = EpisodeFailover::query()
        .filter(EpisodeFailover::episode_id.eq(episode_id))
        .pluck(EpisodeFailover::episode_failover_id)
        .await?;
    EpisodeFailover::query()
        .filter(EpisodeFailover::episode_id.eq(episode_id))
        .delete()
        .await?;
    if !clone_ids.is_empty() {
        Episode::query()
            .filter(Episode::id.is_in(clone_ids) & Episode::is_custom.eq(true) & Episode::aio_item_id.is_not_null())
            .delete()
            .await?;
    }
    Ok(())
}
