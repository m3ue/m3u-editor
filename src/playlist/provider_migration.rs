//! Provider migration's preview (`ProviderMigrationPlanner`, `ChannelMatchResolver` and the
//! Migrate Provider page's writes): which of an expired provider's live channels map onto a
//! working replacement playlist's, and what happens to their EPG mappings, kept in
//! `provider_migration_plan_rows` for the review table.

use std::collections::{BTreeMap, HashMap, HashSet};

use laravel::db::{self, Values, col};
use laravel::str::Uuid;
use laravel::time::Timestamp;
use sha2::{Digest, Sha256};

use crate::models::{Channel, EpgChannel, Playlist, ProviderMigrationPlanRow};
use crate::playlist::output::alias::tag_name;
use crate::playlist::output::channels::CHANNEL_MORPH;

/// `ChannelMatchResolver::PASS_TVG_ID`, `PASS_NAME` and `PASS_TITLE`.
pub const PASS_TVG_ID: &str = "tvg_id";
pub const PASS_NAME: &str = "name";
pub const PASS_TITLE: &str = "title";

/// `ChannelMatchResolver::DEFAULT_PASSES`.
pub const DEFAULT_PASSES: [&str; 3] = [PASS_TVG_ID, PASS_NAME, PASS_TITLE];

/// The fields a migration may copy onto a matched channel (`COPYABLE_FIELDS`), and the
/// page's defaults.
pub const DEFAULT_FIELDS: [&str; 4] = ["enabled", "group", "sort", "channel"];

/// `ChannelMatchResolver::normalize()`: lowercased, trimmed, inner whitespace collapsed; none
/// when that leaves nothing.
pub fn normalize(value: Option<&str>) -> Option<String> {
    let value = value?;
    // PHP's `trim()` set, then `preg_replace('/\s+/', ' ')` (ASCII whitespace)
    let trimmed = value.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B']).to_lowercase();
    let mut normalized = String::with_capacity(trimmed.len());
    let mut in_space = false;
    for c in trimmed.chars() {
        if matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0B' | '\x0C') {
            if !in_space {
                normalized.push(' ');
            }
            in_space = true;
        } else {
            normalized.push(c);
            in_space = false;
        }
    }
    (!normalized.is_empty()).then_some(normalized)
}

/// A live channel, with what matching and the review table read.
#[derive(Clone, Debug, Default, db::FromRow)]
pub struct LiveChannel {
    pub id: i64,
    pub name: Option<String>,
    pub name_custom: Option<String>,
    pub title: Option<String>,
    pub title_custom: Option<String>,
    pub stream_id: Option<String>,
    pub stream_id_custom: Option<String>,
    pub group: Option<String>,
    pub epg_channel_id: Option<i64>,
}

impl LiveChannel {
    /// `keyFor()`: `custom ?? original`, so an empty custom value has no key.
    fn key(&self, pass: &str) -> Option<String> {
        let pick = |custom: &Option<String>, original: &Option<String>| custom.clone().or_else(|| original.clone());
        match pass {
            PASS_TVG_ID => normalize(pick(&self.stream_id_custom, &self.stream_id).as_deref()),
            PASS_NAME => normalize(pick(&self.name_custom, &self.name).as_deref()),
            PASS_TITLE => normalize(pick(&self.title_custom, &self.title).as_deref()),
            _ => None,
        }
    }

    /// `channelDisplayName()`: the name, else the title (some providers only fill the title).
    pub fn display_name(&self) -> Option<String> {
        [&self.name_custom, &self.name, &self.title_custom, &self.title]
            .into_iter()
            .find_map(|value| value.clone().filter(|value| !value.is_empty() && value != "0"))
    }

    /// The summary's stream id (`stream_id_custom ?: stream_id`).
    pub fn shown_stream_id(&self) -> Option<String> {
        self.stream_id_custom
            .clone()
            .filter(|value| !value.is_empty() && value != "0")
            .or_else(|| self.stream_id.clone())
    }

    /// The change-match option label: `name (stream id)`.
    pub fn label(&self) -> String {
        format!(
            "{} ({})",
            self.display_name().unwrap_or_default(),
            self.shown_stream_id().unwrap_or_default()
        )
        .trim()
        .to_owned()
    }
}

/// A playlist's live channels (`loadLiveChannels()`).
pub async fn live_channels(playlist_id: i64) -> laravel::Result<Vec<LiveChannel>> {
    db::table("channels")
        .filter(col("playlist_id").eq(playlist_id))
        .filter(col("is_vod").eq(false))
        .filter(col("is_aio_failover_clone").eq(false))
        .order_by(col("id").asc())
        .select([
            "id",
            "name",
            "name_custom",
            "title",
            "title_custom",
            "stream_id",
            "stream_id_custom",
            "group",
            "epg_channel_id",
        ])
        .get()
        .await
}

/// A source channel the passes matched.
#[derive(Debug, PartialEq)]
pub struct Matched {
    pub source_id: i64,
    pub target_id: i64,
    pub pass: &'static str,
}

/// A source channel whose key the target side shares between several channels.
#[derive(Debug, PartialEq)]
pub struct Ambiguous {
    pub source_id: i64,
    pub pass: &'static str,
    pub target_ids: Vec<i64>,
}

/// `resolve()`'s result.
#[derive(Debug, Default)]
pub struct Resolution {
    pub matched: Vec<Matched>,
    pub ambiguous: Vec<Ambiguous>,
    pub unmatched_source: Vec<i64>,
    pub unmatched_target: Vec<i64>,
}

/// `ChannelMatchResolver::resolve()`: each pass in turn, over the source channels the earlier
/// ones left, accepting only a key that's unique on both sides and a target not taken yet.
pub fn resolve(source: &[LiveChannel], target: &[LiveChannel], passes: &[&'static str]) -> Resolution {
    // `buildIndex()`: a pass's keys, each with the channels that have it
    fn index<'a>(channels: &[&'a LiveChannel], pass: &str) -> HashMap<String, Vec<&'a LiveChannel>> {
        let mut by_key: HashMap<String, Vec<&LiveChannel>> = HashMap::new();
        for channel in channels {
            if let Some(key) = channel.key(pass) {
                by_key.entry(key).or_default().push(channel);
            }
        }
        by_key
    }

    let targets: Vec<&LiveChannel> = target.iter().collect();
    let mut matched: Vec<Matched> = Vec::new();
    // In PHP's array order: a replaced entry keeps its place, an unset one goes
    let mut ambiguous: Vec<Ambiguous> = Vec::new();
    let mut taken: HashSet<i64> = HashSet::new();
    let mut remaining: Vec<&LiveChannel> = source.iter().collect();

    fn set_ambiguous(ambiguous: &mut Vec<Ambiguous>, entry: Ambiguous) {
        match ambiguous
            .iter_mut()
            .find(|existing| existing.source_id == entry.source_id)
        {
            Some(existing) => *existing = entry,
            None => ambiguous.push(entry),
        }
    }

    for pass in passes {
        if remaining.is_empty() {
            break;
        }
        let source_index = index(&remaining, pass);
        let target_index = index(&targets, pass);
        let colliding = |key: &str| target_index.get(key).filter(|rows| rows.len() > 1);
        let mut still_remaining = Vec::new();
        for channel in remaining {
            let key = channel.key(pass);
            let source_collides = key
                .as_deref()
                .is_some_and(|key| source_index.get(key).is_some_and(|rows| rows.len() > 1));
            if key.is_none() || source_collides {
                if let Some(rows) = key.as_deref().and_then(colliding)
                    && !ambiguous.iter().any(|entry| entry.source_id == channel.id)
                {
                    ambiguous.push(Ambiguous {
                        source_id: channel.id,
                        pass,
                        target_ids: rows.iter().map(|row| row.id).collect(),
                    });
                }
                still_remaining.push(channel);
                continue;
            }
            let key = key.unwrap_or_default();
            if let Some(rows) = colliding(&key) {
                set_ambiguous(
                    &mut ambiguous,
                    Ambiguous {
                        source_id: channel.id,
                        pass,
                        target_ids: rows.iter().map(|row| row.id).collect(),
                    },
                );
                still_remaining.push(channel);
                continue;
            }
            let Some(target_channel) = target_index.get(&key).and_then(|rows| rows.first()) else {
                still_remaining.push(channel);
                continue;
            };
            // Never two source channels onto one target channel, across passes
            if taken.contains(&target_channel.id) {
                still_remaining.push(channel);
                continue;
            }
            matched.push(Matched {
                source_id: channel.id,
                target_id: target_channel.id,
                pass,
            });
            taken.insert(target_channel.id);
            ambiguous.retain(|entry| entry.source_id != channel.id);
        }
        remaining = still_remaining;
    }

    let unmatched_source = remaining
        .iter()
        .map(|channel| channel.id)
        .filter(|id| !ambiguous.iter().any(|entry| entry.source_id == *id))
        .collect();
    let unmatched_target = target
        .iter()
        .map(|channel| channel.id)
        .filter(|id| !taken.contains(id))
        .collect();
    Resolution {
        matched,
        ambiguous,
        unmatched_source,
        unmatched_target,
    }
}

/// An EPG proposal (`epgProposal()`): its status (`none`, `unavailable`, `ok` or `conflict`)
/// and the EPG channel it would set.
#[derive(Debug, PartialEq)]
pub struct EpgProposal {
    pub status: &'static str,
    pub epg_channel_id: Option<i64>,
}

impl EpgProposal {
    fn none() -> Self {
        Self {
            status: "none",
            epg_channel_id: None,
        }
    }
}

/// `epgIdentityKeys()`: an EPG channel's normalized id, names and other display names.
fn epg_identity_keys(channel: &EpgChannel) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    let others = channel
        .additional_display_names
        .as_ref()
        .map(|names| names.0.clone())
        .unwrap_or_default();
    let values = [
        channel.channel_id.clone(),
        Some(channel.name.clone()),
        channel.display_name.clone(),
    ]
    .into_iter()
    .chain(others.into_iter().map(Some));
    for value in values {
        if let Some(key) = normalize(value.as_deref())
            && !keys.contains(&key)
        {
            keys.push(key);
        }
    }
    keys
}

/// `buildTargetEpgIndex()`: the target's own EPG channels (from its EPG maps and EPGs) by
/// identity, the first one winning.
pub async fn target_epg_index(target: &Playlist) -> laravel::Result<HashMap<String, i64>> {
    let mut epg_ids: Vec<i64> = db::table("epg_maps")
        .filter(col("playlist_id").eq(target.id))
        .pluck("epg_id")
        .await?;
    epg_ids.extend(
        db::table("epgs")
            .filter(col("playlist_id").eq(target.id))
            .pluck::<i64>("id")
            .await?,
    );
    epg_ids.sort_unstable();
    epg_ids.dedup();
    let mut index = HashMap::new();
    if epg_ids.is_empty() {
        return Ok(index);
    }
    let channels = EpgChannel::query()
        .filter(EpgChannel::epg_id.is_in(epg_ids))
        .order_by(EpgChannel::id.asc())
        .get()
        .await?;
    for channel in &channels {
        for key in epg_identity_keys(channel) {
            index.entry(key).or_insert(channel.id);
        }
    }
    Ok(index)
}

/// `epgProposal()`: the target provider's EPG channel with the source mapping's identity, else
/// the source's mapping as is; a conflict when the target channel maps elsewhere already.
pub async fn epg_proposal(
    source: &Playlist,
    source_channel: &LiveChannel,
    target_channel: &LiveChannel,
    index: &HashMap<String, i64>,
) -> laravel::Result<EpgProposal> {
    let Some(source_epg_id) = source_channel.epg_channel_id.filter(|id| *id != 0) else {
        return Ok(EpgProposal::none());
    };
    let source_epg = EpgChannel::query().find(source_epg_id).await?;
    let Some(source_epg) = source_epg.filter(|epg| Some(epg.user_id) == source.user_id) else {
        return Ok(EpgProposal {
            status: "unavailable",
            epg_channel_id: None,
        });
    };
    let proposed = epg_identity_keys(&source_epg)
        .iter()
        .find_map(|key| index.get(key).copied())
        .unwrap_or(source_epg_id);
    let current = target_channel.epg_channel_id.filter(|id| *id != 0);
    Ok(EpgProposal {
        status: if current.is_some_and(|current| current != proposed) {
            "conflict"
        } else {
            "ok"
        },
        epg_channel_id: Some(proposed),
    })
}

/// `ProviderMigrationPlanner::fingerprint()`: both playlists' live channels summarized (count,
/// newest `updated_at`, lowest and highest id), hashed.
pub async fn fingerprint(source_id: i64, target_id: i64) -> laravel::Result<String> {
    async fn summarize(playlist_id: i64) -> laravel::Result<String> {
        let channels = Channel::query()
            .filter(Channel::is_aio_failover_clone.eq(false))
            .filter(Channel::playlist_id.eq(playlist_id))
            .filter(Channel::is_vod.eq(false));
        let newest = channels.max::<laravel::time::civil::DateTime>("updated_at").await?;
        Ok(format!(
            "{}:{}:{}:{}",
            channels.count().await?,
            newest
                .map(|at| at.strftime("%Y-%m-%d %H:%M:%S").to_string())
                .unwrap_or_default(),
            channels.min::<i64>("id").await?.unwrap_or(0),
            channels.max::<i64>("id").await?.unwrap_or(0),
        ))
    }
    let text = format!(
        "{source_id}|{}||{target_id}|{}",
        summarize(source_id).await?,
        summarize(target_id).await?
    );
    Ok(hex::encode(Sha256::digest(text.as_bytes())))
}

/// A built preview: its rows' session, the plan's fingerprint, and its counts.
pub struct Preview {
    pub session_key: Uuid,
    pub fingerprint: String,
    pub matched: usize,
    pub total: usize,
}

/// `buildPreview()`: the plan (`ProviderMigrationPlanner::plan()`) kept as the user's only
/// preview rows (theirs and anyone's stale ones dropped first): matched rows included,
/// ambiguous and unmatched ones not.
pub async fn build_preview(
    user_id: i64,
    source: &Playlist,
    target: &Playlist,
    passes: &[&'static str],
    preserve_epg: bool,
    now: Timestamp,
) -> laravel::Result<Preview> {
    let source_rows = live_channels(source.id).await?;
    let target_rows = live_channels(target.id).await?;
    let resolution = resolve(&source_rows, &target_rows, passes);
    let source_by_id: HashMap<i64, &LiveChannel> = source_rows.iter().map(|row| (row.id, row)).collect();
    let target_by_id: HashMap<i64, &LiveChannel> = target_rows.iter().map(|row| (row.id, row)).collect();
    let epg_index = if preserve_epg {
        target_epg_index(target).await?
    } else {
        HashMap::new()
    };
    let fingerprint = fingerprint(source.id, target.id).await?;
    let session_key = laravel::str::uuid();

    ProviderMigrationPlanRow::query()
        .filter(ProviderMigrationPlanRow::user_id.eq(user_id))
        .delete()
        .await?;
    prune_stale_rows(now).await?;

    let all_source_ids: Vec<i64> = resolution
        .matched
        .iter()
        .map(|row| row.source_id)
        .chain(resolution.ambiguous.iter().map(|row| row.source_id))
        .chain(resolution.unmatched_source.iter().copied())
        .collect();
    let memberships = custom_playlist_index(user_id, &all_source_ids).await?;
    let names = |source_id: i64| memberships.get(&source_id).map(|names| serde_json::json!(names));

    let base = |channel: &LiveChannel| {
        Values::new()
            .set("session_key", session_key)
            .set("user_id", user_id)
            .set("source_playlist_id", source.id)
            .set("target_playlist_id", target.id)
            .set("source_channel_id", channel.id)
            .set("source_name", channel.display_name())
            .set("source_stream_id", channel.shown_stream_id())
            .set("source_group", channel.group.clone())
            .set("custom_playlist_names", names(channel.id))
            // Every row names the same columns, as one insert needs
            .set("suggested_target_channel_id", None::<i64>)
            .set("matched_target_channel_id", None::<i64>)
            .set("matched_target_name", None::<String>)
            .set("matched_target_stream_id", None::<String>)
            .set("match_pass", None::<String>)
            .set("candidate_target_channel_ids", None::<serde_json::Value>)
            .set("epg_channel_id", None::<i64>)
            .set("created_at", now)
            .set("updated_at", now)
    };
    let mut rows: Vec<Values> = Vec::new();
    let mut matched = 0;
    for pair in &resolution.matched {
        let (Some(source_channel), Some(target_channel)) =
            (source_by_id.get(&pair.source_id), target_by_id.get(&pair.target_id))
        else {
            continue;
        };
        matched += 1;
        let epg = if preserve_epg {
            Some(epg_proposal(source, source_channel, target_channel, &epg_index).await?)
        } else {
            None
        };
        rows.push(
            base(source_channel)
                .set("suggested_target_channel_id", target_channel.id)
                .set("matched_target_channel_id", target_channel.id)
                .set("matched_target_name", target_channel.display_name())
                .set("matched_target_stream_id", target_channel.shown_stream_id())
                .set("match_pass", pair.pass)
                .set("bucket", "matched")
                .set("include", true)
                .set(
                    "epg_channel_id",
                    epg.as_ref()
                        .filter(|epg| ["ok", "conflict"].contains(&epg.status))
                        .and_then(|epg| epg.epg_channel_id),
                )
                .set("epg_status", epg.as_ref().map_or("none", |epg| epg.status))
                .set("epg_confirmed", false),
        );
    }
    for entry in &resolution.ambiguous {
        let Some(source_channel) = source_by_id.get(&entry.source_id) else {
            continue;
        };
        let candidates: Vec<i64> = entry
            .target_ids
            .iter()
            .copied()
            .filter(|id| target_by_id.contains_key(id))
            .collect();
        rows.push(
            base(source_channel)
                .set("match_pass", entry.pass)
                .set("bucket", "ambiguous")
                .set("candidate_target_channel_ids", serde_json::json!(candidates))
                .set("include", false)
                .set("epg_status", "none")
                .set("epg_confirmed", false),
        );
    }
    for source_id in &resolution.unmatched_source {
        let Some(source_channel) = source_by_id.get(source_id) else {
            continue;
        };
        rows.push(
            base(source_channel)
                .set("bucket", "unmatched")
                .set("include", false)
                .set("epg_status", "none")
                .set("epg_confirmed", false),
        );
    }
    let total = rows.len();
    for chunk in rows.chunks(500) {
        db::table("provider_migration_plan_rows").insert(chunk.to_vec()).await?;
    }
    Ok(Preview {
        session_key,
        fingerprint,
        matched,
        total,
    })
}

/// `buildCustomPlaylistIndex()`: for each source channel, the user's Custom Playlists that
/// curate it (by name), each with its custom group tag when it has one.
async fn custom_playlist_index(user_id: i64, channel_ids: &[i64]) -> laravel::Result<BTreeMap<i64, Vec<String>>> {
    #[derive(db::FromRow)]
    struct Membership {
        channel_id: i64,
        custom_playlist_name: String,
        uuid: String,
    }
    #[derive(db::FromRow)]
    struct Tagged {
        taggable_id: i64,
        name: serde_json::Value,
        r#type: Option<String>,
    }
    let mut index: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    let mut ids = channel_ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Ok(index);
    }
    let memberships: Vec<Membership> = db::table("channel_custom_playlist as ccp")
        .join("custom_playlists as cp", col("cp.id").eq(col("ccp.custom_playlist_id")))
        .filter(col("cp.user_id").eq(user_id))
        .filter(col("ccp.channel_id").is_in(ids))
        .order_by(col("cp.name").asc())
        .select(["ccp.channel_id", "cp.name as custom_playlist_name", "cp.uuid"])
        .get()
        .await?;
    if memberships.is_empty() {
        return Ok(index);
    }
    let mut member_ids: Vec<i64> = memberships.iter().map(|membership| membership.channel_id).collect();
    member_ids.sort_unstable();
    member_ids.dedup();
    // The channels' tags, in the relation's order
    let tags: Vec<Tagged> = db::table("taggables")
        .join("tags", col("tags.id").eq(col("taggables.tag_id")))
        .filter(col("taggables.taggable_type").eq(CHANNEL_MORPH))
        .filter(col("taggables.taggable_id").is_in(member_ids))
        .order_by(col("tags.order_column").asc())
        .order_by(col("tags.id").asc())
        .select(["taggables.taggable_id", "tags.name", "tags.type"])
        .get()
        .await?;
    for membership in memberships {
        let mut label = membership.custom_playlist_name;
        if let Some(tag) = tags.iter().find(|tag| {
            tag.taggable_id == membership.channel_id && tag.r#type.as_deref() == Some(membership.uuid.as_str())
        }) {
            label = format!("{label} ({})", tag_name(&tag.name));
        }
        index.entry(membership.channel_id).or_default().push(label);
    }
    Ok(index)
}

/// `pruneStalePlanRows()`: previews older than the two hour review window.
pub async fn prune_stale_rows(now: Timestamp) -> laravel::Result<()> {
    let cutoff = now - laravel::time::SignedDuration::from_hours(2);
    db::table("provider_migration_plan_rows")
        .filter(col("created_at").lt(cutoff))
        .delete()
        .await?;
    Ok(())
}

/// `applyMatchChoice()`'s outcome: the source channels whose rows lost their match to it.
pub struct MatchChange {
    pub displaced: Vec<String>,
}

/// `applyMatchChoice()`: a row pointed at a replacement channel (taking it from any other row
/// of the preview, as matches are one to one), or at none; its EPG proposal recomputed for a
/// new match when EPG mappings are kept.
pub async fn change_match(
    row_id: i64,
    session_key: Uuid,
    source: &Playlist,
    target: &Playlist,
    channel: Option<&LiveChannel>,
    preserve_epg: bool,
    now: Timestamp,
) -> laravel::Result<MatchChange> {
    #[derive(db::FromRow)]
    struct PlanRow {
        id: i64,
        source_channel_id: i64,
        source_name: Option<String>,
        bucket: String,
        include: bool,
    }
    let Some(row): Option<PlanRow> = db::table("provider_migration_plan_rows")
        .filter(col("id").eq(row_id) & col("session_key").eq(session_key))
        .select(["id", "source_channel_id", "source_name", "bucket", "include"])
        .first()
        .await?
    else {
        return Ok(MatchChange { displaced: Vec::new() });
    };
    let mut displaced = Vec::new();
    if let Some(channel) = channel {
        let others: Vec<PlanRow> = db::table("provider_migration_plan_rows")
            .filter(col("session_key").eq(session_key))
            .filter(col("matched_target_channel_id").eq(channel.id))
            .filter(col("id").ne(row.id))
            .select(["id", "source_channel_id", "source_name", "bucket", "include"])
            .get()
            .await?;
        if !others.is_empty() {
            db::table("provider_migration_plan_rows")
                .filter(col("id").is_in(others.iter().map(|other| other.id).collect::<Vec<_>>()))
                .update(
                    Values::new()
                        .set("matched_target_channel_id", None::<i64>)
                        .set("matched_target_name", None::<String>)
                        .set("matched_target_stream_id", None::<String>)
                        .set("bucket", "unmatched")
                        .set("include", false)
                        .set("epg_channel_id", None::<i64>)
                        .set("epg_status", "none")
                        .set("epg_confirmed", false)
                        .set("updated_at", now),
                )
                .await?;
            displaced = others
                .into_iter()
                .map(|other| other.source_name.unwrap_or_default())
                .collect();
        }
    }

    let mut epg = EpgProposal::none();
    if let Some(channel) = channel.filter(|_| preserve_epg) {
        let source_channel: Option<LiveChannel> = db::table("channels")
            .filter(col("id").eq(row.source_channel_id))
            .select([
                "id",
                "name",
                "name_custom",
                "title",
                "title_custom",
                "stream_id",
                "stream_id_custom",
                "group",
                "epg_channel_id",
            ])
            .first()
            .await?;
        if let Some(source_channel) = source_channel {
            let index = target_epg_index(target).await?;
            epg = epg_proposal(source, &source_channel, channel, &index).await?;
        }
    }
    let bucket = match channel {
        Some(_) => "matched".to_owned(),
        None if row.bucket == "matched" => "unmatched".to_owned(),
        None => row.bucket,
    };
    db::table("provider_migration_plan_rows")
        .filter(col("id").eq(row.id))
        .update(
            Values::new()
                .set("matched_target_channel_id", channel.map(|channel| channel.id))
                .set("matched_target_name", channel.and_then(LiveChannel::display_name))
                .set(
                    "matched_target_stream_id",
                    channel.and_then(|channel| channel.stream_id.clone()),
                )
                .set("bucket", bucket)
                .set("include", channel.is_some() || row.include)
                .set(
                    "epg_channel_id",
                    epg.epg_channel_id.filter(|_| ["ok", "conflict"].contains(&epg.status)),
                )
                .set("epg_status", epg.status)
                .set("epg_confirmed", false)
                .set("updated_at", now),
        )
        .await?;
    Ok(MatchChange { displaced })
}

/// What a migration carries across (the page's options).
pub struct MigrationOptions {
    pub fields: Vec<String>,
    pub overwrite: bool,
    pub preserve_epg: bool,
    pub disable_target_only: bool,
    pub migrate_custom_playlists: bool,
}

/// `MigratePlaylistProvider`'s outcome.
pub enum Applied {
    /// The pairs queued (none when no included row has a replacement).
    Migrating(usize),
    /// The channels changed since the preview.
    Stale,
}

/// `MigratePlaylistProvider` and `CopyAttributesToPlaylist`'s migration mode: the preview's
/// included pairs copied onto the target by the copy job, unless the preview is out of date;
/// the preview's rows then go.
pub async fn apply(
    source: &Playlist,
    target: &Playlist,
    session_key: Uuid,
    plan_fingerprint: Option<&str>,
    options: &MigrationOptions,
) -> laravel::Result<Applied> {
    use crate::playlist::copy_attributes::{Migration, Options, Pair, attribute_mapping};
    let Some(target_user_id) = target.user_id else {
        return Ok(Applied::Migrating(0));
    };
    // `resolvedMap()`: the cursor has no ORDER BY, and neither has this read
    let rows = ProviderMigrationPlanRow::query()
        .filter(ProviderMigrationPlanRow::session_key.eq(session_key))
        .filter(ProviderMigrationPlanRow::include.eq(true))
        .filter(ProviderMigrationPlanRow::matched_target_channel_id.is_not_null())
        .get()
        .await?;
    let pairs: Vec<Pair> = rows
        .into_iter()
        .filter_map(|row| {
            Some(Pair {
                source_id: row.source_channel_id,
                target_id: row.matched_target_channel_id?,
                epg_channel_id: row
                    .epg_channel_id
                    .filter(|epg_channel_id| options.preserve_epg && *epg_channel_id != 0),
                epg_confirmed: row.epg_confirmed,
            })
        })
        .collect();
    if pairs.is_empty() {
        return Ok(Applied::Migrating(0));
    }
    if let Some(expected) = plan_fingerprint
        && expected != fingerprint(source.id, target.id).await?
    {
        return Ok(Applied::Stale);
    }
    let migrating = pairs.len();
    crate::jobs::CopyAttributesToPlaylist {
        options: Options {
            source_id: source.id,
            target_id: target.id,
            target_user_id,
            mapping: attribute_mapping(&options.fields),
            match_attributes: Vec::new(),
            create_if_missing: false,
            overwrite: options.overwrite,
            migration: Some(Migration {
                pairs,
                preserve_epg: options.preserve_epg,
                disable_target_only: options.disable_target_only,
                migrate_custom_playlists: options.migrate_custom_playlists,
            }),
        },
        timezone: Some(crate::support::settings::GeneralSettings::load().await?.timezone_name()),
        context: serde_json::json!({ "source_id": source.id, "target_id": target.id, "migration_mode": true }),
    }
    .dispatch()
    .await?;
    ProviderMigrationPlanRow::query()
        .filter(ProviderMigrationPlanRow::session_key.eq(session_key))
        .delete()
        .await?;
    Ok(Applied::Migrating(migrating))
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_PASSES, LiveChannel, PASS_NAME, PASS_TVG_ID, normalize, resolve};

    fn row(id: i64, stream_id: Option<&str>, name: Option<&str>, title: Option<&str>) -> LiveChannel {
        LiveChannel {
            id,
            stream_id: stream_id.map(str::to_owned),
            name: name.map(str::to_owned),
            title: title.map(str::to_owned),
            ..LiveChannel::default()
        }
    }

    #[test]
    fn normalizes_case_and_whitespace_like_php() {
        assert_eq!(normalize(Some("  Zee   TV ")).as_deref(), Some("zee tv"));
        assert_eq!(normalize(Some("ZEE TV")).as_deref(), Some("zee tv"));
        assert_eq!(normalize(Some("")), None);
        assert_eq!(normalize(None), None);
        assert_eq!(normalize(Some("Äther Kanal")), normalize(Some("äther kanal")));
    }

    #[test]
    fn resolves_like_php() {
        // A unique shared tvg id, then name when the tvg id is empty
        let matched = resolve(
            &[row(1, Some("945"), Some("Zee TV"), None)],
            &[row(10, Some("945"), Some("Zee Television"), None)],
            &DEFAULT_PASSES,
        );
        assert_eq!(
            (matched.matched[0].target_id, matched.matched[0].pass),
            (10, PASS_TVG_ID)
        );
        let by_name = resolve(
            &[row(1, Some(""), Some("Zee TV"), Some("Zee"))],
            &[row(10, None, Some("ZEE TV"), Some("Something Else"))],
            &DEFAULT_PASSES,
        );
        assert_eq!((by_name.matched[0].target_id, by_name.matched[0].pass), (10, PASS_NAME));

        // Colliding target keys are ambiguous; colliding source keys don't match
        let ambiguous = resolve(
            &[row(1, None, Some("Sports"), None)],
            &[row(10, None, Some("Sports"), None), row(11, None, Some("SPORTS"), None)],
            &[PASS_NAME],
        );
        assert!(ambiguous.matched.is_empty());
        assert_eq!(ambiguous.ambiguous[0].target_ids, [10, 11]);
        let colliding = resolve(
            &[row(1, None, Some("News"), None), row(2, None, Some("news"), None)],
            &[row(10, None, Some("News"), None)],
            &[PASS_NAME],
        );
        assert!(colliding.matched.is_empty());
        assert_eq!(colliding.unmatched_source, [1, 2]);

        // Never two source rows onto one target row, and the targets left over are listed
        let once = resolve(
            &[row(1, Some("945"), Some("A"), None), row(2, None, Some("zee"), None)],
            &[row(10, Some("945"), Some("Zee"), None)],
            &DEFAULT_PASSES,
        );
        assert_eq!(once.matched.len(), 1);
        assert_eq!(once.unmatched_source, [2]);
        let leftover = resolve(
            &[row(1, Some("945"), None, None)],
            &[row(10, Some("945"), None, None), row(11, Some("999"), None, None)],
            &DEFAULT_PASSES,
        );
        assert_eq!(leftover.unmatched_target, [11]);
    }
}
