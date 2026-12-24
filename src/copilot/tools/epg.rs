//! The EPG mapper: `EpgMappingStateTool` (how much of each playlist and group is mapped),
//! `EpgChannelMatcherTool` (a group's unmapped channels matched against an EPG, as a map run
//! would) and `EpgMappingApplyTool` (the matches the user approved, written).

use std::collections::{BTreeMap, HashSet};

use futures_util::future::BoxFuture;
use laravel::db::{self, Condition, Values, col};
use serde_json::{Value, json};

use crate::copilot::{Context, Tool, integer, json_argument, schema, string};
use crate::epg::mapping;
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::models::{Channel, EpgMap};
use laravel::lang;

/// `scopeEligibleForEpgMapping()`.
fn eligible() -> Condition {
    col("is_vod").eq(false) & col("epg_map_enabled").eq(true)
}

/// PHP's `str_pad($text, $width)`, which counts bytes.
fn pad(text: &str, width: usize) -> String {
    format!("{text}{}", " ".repeat(width.saturating_sub(text.len())))
}

async fn epg_name(id: i64, user_id: i64) -> laravel::Result<Option<String>> {
    db::table("epgs")
        .filter(col("id").eq(id) & col("user_id").eq(user_id))
        .value::<String>("name")
        .await
}

async fn playlist_name(id: i64, user_id: i64) -> laravel::Result<Option<String>> {
    db::table("playlists")
        .filter(col("id").eq(id) & col("user_id").eq(user_id))
        .value::<String>("name")
        .await
}

pub struct MappingState;

impl Tool for MappingState {
    fn name(&self) -> &'static str {
        "epg_mapping_state"
    }

    fn label(&self) -> &'static str {
        "Check EPG mapping"
    }

    fn description(&self, _: &Context) -> String {
        "Show EPG mapping state. FIRST CALL: always omit playlist_id. This lists every playlist with mapped/unmapped counts so the user can choose one. SECOND CALL: pass the playlist_id the user chose to get a per-group breakdown. Never guess or infer a playlist_id; always list playlists first and let the user pick.".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({
                "playlist_id": {"type": "integer", "description": lang::get!("The playlist ID chosen by the user. Omit on the first call. You must list playlists first so the user can select one.")},
                "group": {"type": "string", "description": lang::get!("Filter to a specific group within the playlist. Omit to show all groups.")},
            }),
            &[],
        )
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            let user_id = context.user.id;
            match integer(&arguments, "playlist_id").filter(|id| *id > 0) {
                Some(playlist_id) => {
                    // `trim((string) $group)`: a sent empty group filters on ''
                    let group =
                        (!arguments["group"].is_null()).then(|| string(&arguments, "group").unwrap_or_default());
                    playlist_state(user_id, playlist_id, group).await
                }
                None => list_playlists(user_id).await,
            }
        })
    }
}

async fn list_playlists(user_id: i64) -> laravel::Result<String> {
    let playlists: Vec<(i64, String)> = db::table("playlists")
        .select(["id", "name"])
        .filter(col("user_id").eq(user_id))
        .filter(
            col("source_type").is_null() | col("source_type").is_not_in(["emby", "jellyfin", "plex", "local_media"]),
        )
        .order_by(col("name").asc())
        .get()
        .await?;
    if playlists.is_empty() {
        return Ok("No playlists found.".into());
    }
    let stats: Vec<(i64, i64, i64)> = db::table("channels")
        .select(["playlist_id"])
        .add_select([
            db::raw!("COUNT(*)::bigint").alias("total"),
            db::raw!("COUNT(epg_channel_id)::bigint").alias("mapped"),
        ])
        .filter(col("playlist_id").is_in(playlists.iter().map(|(id, _)| *id).collect::<Vec<_>>()))
        .filter(col("user_id").eq(user_id) & eligible())
        .group_by(["playlist_id"])
        .get()
        .await?;
    let mut lines = vec![
        "Available playlists (id | name | mapped/total | unmapped):".to_owned(),
        String::new(),
    ];
    for (id, name) in &playlists {
        let (total, mapped) = stats
            .iter()
            .find(|(playlist_id, ..)| playlist_id == id)
            .map_or((0, 0), |(_, total, mapped)| (*total, *mapped));
        lines.push(format!(
            "  #{id} {name} - {mapped}/{total} mapped, {} unmapped",
            total - mapped
        ));
    }
    lines.push(String::new());
    lines.push("Ask the user which playlist to work on, then call this tool again with that playlist_id to see the per-group breakdown.".into());
    Ok(lines.join("\n"))
}

async fn playlist_state(user_id: i64, playlist_id: i64, group: Option<String>) -> laravel::Result<String> {
    let Some(name) = playlist_name(playlist_id, user_id).await? else {
        return Ok(format!("Playlist #{playlist_id} not found."));
    };
    let mut condition = col("playlist_id").eq(playlist_id) & col("user_id").eq(user_id) & eligible();
    if let Some(group) = &group {
        condition &= col("group").eq(group.as_str());
    }
    let mut rows: Vec<(Option<String>, i64, i64)> = db::table("channels")
        .select(["group"])
        .add_select([
            db::raw!("COUNT(*)::bigint").alias("total"),
            db::raw!("COUNT(epg_channel_id)::bigint").alias("mapped"),
        ])
        .filter(condition)
        .group_by(["group"])
        .get()
        .await?;
    if rows.is_empty() {
        let suffix = group
            .as_deref()
            .filter(|group| !group.is_empty())
            .map(|group| format!(" group \"{group}\""))
            .unwrap_or_default();
        return Ok(format!(
            "No eligible live TV channels found in playlist #{playlist_id}{suffix}."
        ));
    }
    // `sortByDesc('unmapped')`, stable
    rows.sort_by_key(|(_, total, mapped)| std::cmp::Reverse(total - mapped));

    let rule = "-".repeat(72);
    let mut lines = vec![
        format!("EPG Mapping State - {name} (id: {playlist_id})"),
        String::new(),
        format!("{}{}{}Total", pad("Group", 42), pad("Mapped", 10), pad("Unmapped", 10)),
        rule.clone(),
    ];
    let (mut all_total, mut all_mapped) = (0, 0);
    for (group, total, mapped) in &rows {
        let label: String = group.as_deref().unwrap_or("(no group)").chars().take(40).collect();
        lines.push(format!(
            "{}{}{}{total}",
            pad(&label, 42),
            pad(&mapped.to_string(), 10),
            pad(&(total - mapped).to_string(), 10)
        ));
        all_total += total;
        all_mapped += mapped;
    }
    lines.push(rule);
    lines.push(format!(
        "{}{}{}{all_total}",
        pad("TOTAL", 42),
        pad(&all_mapped.to_string(), 10),
        pad(&(all_total - all_mapped).to_string(), 10)
    ));
    if group.is_none() {
        lines.push(String::new());
        lines.push(epg_sources(user_id).await?);
        lines.push(String::new());
        lines.push("Ask the user which group to work on and which EPG source to use, then call epg_channel_matcher with playlist_id, group, and epg_id.".into());
    }
    Ok(lines.join("\n"))
}

/// `listEpgSources()`.
async fn epg_sources(user_id: i64) -> laravel::Result<String> {
    let epgs: Vec<(i64, String)> = db::table("epgs")
        .select(["id", "name"])
        .filter(col("user_id").eq(user_id))
        .order_by(col("name").asc())
        .get()
        .await?;
    if epgs.is_empty() {
        return Ok("No EPG sources found. The user will need to add one before mapping can begin.".into());
    }
    let mut lines = vec!["Available EPG sources:".to_owned()];
    lines.extend(epgs.iter().map(|(id, name)| format!("  #{id} {name}")));
    Ok(lines.join("\n"))
}

pub struct ChannelMatcher;

impl Tool for ChannelMatcher {
    fn name(&self) -> &'static str {
        "epg_channel_matcher"
    }

    fn label(&self) -> &'static str {
        "Match channels to the EPG"
    }

    fn description(&self, _: &Context) -> String {
        "Match unmapped IPTV channels in a playlist group to EPG guide channels. Strips IPTV prefixes (US:, UK:, PM:, etc.) and quality suffixes (| HD, | FHD, etc.) from channel names, then finds EPG candidates using exact and fuzzy matching. Returns exact matches ready to auto-apply, fuzzy candidates for human review, and unresolved channels. Always ask the user which EPG source (epg_id) to use. Call epg_mapping_state first to identify the playlist and group.".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({
                "playlist_id": {"type": "integer", "description": lang::get!("The playlist ID containing the channels to match.")},
                "group": {"type": "string", "description": lang::get!("The channel group name to process (e.g. \"UNITED STATES\").")},
                "epg_id": {"type": "integer", "description": lang::get!("The EPG source ID to match against. Always ask the user which EPG source to use before calling this tool.")},
                "limit": {"type": "integer", "description": lang::get!("Channels to process per call (default: 50, max: 100). Use with offset for pagination.")},
                "offset": {"type": "integer", "description": lang::get!("Channels to skip (default: 0). Increment by limit to page through a large group.")},
            }),
            &["playlist_id", "group", "epg_id"],
        )
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            let user_id = context.user.id;
            let playlist_id = integer(&arguments, "playlist_id").unwrap_or(0);
            let group = string(&arguments, "group").unwrap_or_default();
            let epg_id = integer(&arguments, "epg_id").unwrap_or(0);
            let limit = integer(&arguments, "limit").unwrap_or(50).clamp(1, 100);
            let offset = integer(&arguments, "offset").unwrap_or(0).max(0);

            let Some(playlist) = playlist_name(playlist_id, user_id).await? else {
                return Ok(format!("Playlist #{playlist_id} not found."));
            };
            let Some(epg) = epg_name(epg_id, user_id).await? else {
                return Ok(format!("EPG source #{epg_id} not found."));
            };
            let in_group = || {
                Channel::query()
                    .filter(Channel::playlist_id.eq(playlist_id) & Channel::user_id.eq(user_id))
                    .filter(Channel::group.eq(group.as_str()))
                    .filter(eligible())
            };
            let unmapped = || in_group().filter(Channel::epg_channel_id.is_null());
            let total_unmapped = unmapped().count().await? as i64;
            if total_unmapped == 0 {
                let eligible = in_group().count().await?;
                if eligible == 0 {
                    return Ok(format!(
                        "No eligible live TV channels in group \"{group}\" for playlist #{playlist_id}. The group may contain only VOD content or have EPG mapping disabled."
                    ));
                }
                return Ok(format!(
                    "All {eligible} eligible live TV channel(s) in group \"{group}\" for playlist #{playlist_id} are already mapped."
                ));
            }
            let channels = unmapped()
                .order_by(Channel::name.asc())
                .offset(offset as u64)
                .limit(limit as u64)
                .get()
                .await?;
            let loaded = db::table("epg_channels")
                .filter(col("epg_id").eq(epg_id))
                .exists()
                .await?;
            if !loaded {
                return Ok(format!(
                    "EPG source \"{epg}\" (id: {epg_id}) has no channels loaded. Please sync the EPG source first."
                ));
            }
            // The settings a map run of this playlist and EPG would use
            let settings = EpgMap::query()
                .filter(EpgMap::user_id.eq(user_id))
                .filter(EpgMap::playlist_id.eq(playlist_id))
                .filter(EpgMap::epg_id.eq(epg_id))
                .order_by(EpgMap::id.desc())
                .first()
                .await?
                .map_or_else(|| json!({}), |map| mapping::map_settings(&map));
            let Some(reviews) = mapping::preview(epg_id, &settings, &channels).await? else {
                return Ok(format!("EPG source #{epg_id} not found."));
            };

            let (mut exact, mut fuzzy, mut unresolved) = (Vec::new(), Vec::new(), Vec::new());
            for (channel, review) in channels.iter().zip(&reviews) {
                let original = channel.name.clone().unwrap_or_default();
                let top = review.candidates.first();
                if let (Some(epg_channel_id), Some(top)) = (review.automatic_match, top)
                    && top.confidence == 100
                {
                    exact.push(format!(
                        "  Channel #{} \"{original}\"\n    → {} (epg_channel_id: {epg_channel_id})",
                        channel.id,
                        top.display_name.as_deref().unwrap_or_default()
                    ));
                    continue;
                }
                let heading = format!(
                    "  Channel #{} \"{original}\" → normalized: \"{}\"",
                    channel.id, review.normalized_name
                );
                if review.candidates.is_empty() {
                    unresolved.push(heading);
                    continue;
                }
                let mut entry = vec![heading];
                for (index, candidate) in review.candidates.iter().enumerate() {
                    entry.push(format!(
                        "    {}. {} (epg_channel_id: {}) - {}% - {}; compared \"{}\" as \"{}\"",
                        index + 1,
                        candidate.display_name.as_deref().unwrap_or_default(),
                        candidate.epg_channel_id,
                        candidate.confidence,
                        candidate.reason,
                        candidate.matched_value,
                        candidate.normalized_value
                    ));
                }
                fuzzy.push(entry.join("\n"));
            }

            let pages = (total_unmapped + limit - 1) / limit;
            let mut lines = vec![
                format!("EPG Match Preview - {group} (playlist: {playlist})"),
                format!("EPG Source: {epg} (id: {epg_id})"),
                format!(
                    "Channels {}-{} of {total_unmapped} unmapped (page {}/{pages})",
                    offset + 1,
                    (offset + limit).min(total_unmapped),
                    offset / limit + 1
                ),
                String::new(),
            ];
            for (heading, entries) in [
                ("EXACT MATCHES (confirm with user before applying):", &exact),
                (
                    "FUZZY MATCHES (ask user to choose the correct candidate or skip):",
                    &fuzzy,
                ),
                ("UNRESOLVED (no match found, will remain unmapped):", &unresolved),
            ] {
                if !entries.is_empty() {
                    lines.push(heading.to_owned());
                    lines.extend(entries.iter().cloned());
                    lines.push(String::new());
                }
            }
            lines.push(format!(
                "Summary: {} exact, {} fuzzy, {} unresolved.",
                exact.len(),
                fuzzy.len(),
                unresolved.len()
            ));
            // The same offset, not the next: applying this batch takes its channels out of the
            // unmapped ones, moving the rest up
            if total_unmapped > offset + limit {
                lines.push(format!(
                    "More channels available. After resolving this batch, call this tool again with offset={offset} to continue."
                ));
            }
            lines.push(String::new());
            lines.push("Present this plan to the user. Get approval for the exact matches and resolve the fuzzy ones before calling epg_mapping_apply.".into());
            Ok(lines.join("\n"))
        })
    }
}

pub struct MappingApply;

const INVALID: &str =
    "Invalid mappings format. Expected a JSON array of {\"channel_id\": int, \"epg_channel_id\": int} objects.";

impl Tool for MappingApply {
    fn name(&self) -> &'static str {
        "epg_mapping_apply"
    }

    fn label(&self) -> &'static str {
        "Apply EPG mappings"
    }

    fn description(&self, _: &Context) -> String {
        "Apply confirmed EPG channel mappings from one selected EPG source. Pass epg_id and a JSON array of {\"channel_id\": int, \"epg_channel_id\": int} pairs. Only call this after presenting the mapping plan and receiving explicit approval. Existing mappings are never replaced.".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({
                "epg_id": {"type": "integer", "description": "The selected EPG source ID used to generate these candidates."},
                "mappings": {"type": "string", "description": "JSON array of confirmed mappings. Format: [{\"channel_id\": 123, \"epg_channel_id\": 456}, {\"channel_id\": 124, \"epg_channel_id\": 789}]"},
            }),
            &["epg_id", "mappings"],
        )
    }

    fn approval(&self, _: &Value) -> Option<String> {
        Some(lang::get!("This applies EPG mappings to your channels."))
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            let user_id = context.user.id;
            let epg_id = integer(&arguments, "epg_id").unwrap_or(0);
            if epg_name(epg_id, user_id).await?.is_none() {
                return Ok(format!("EPG source #{epg_id} not found."));
            }
            let raw = &arguments["mappings"];
            if raw.is_null() || raw.as_str().is_some_and(|text| text.trim().is_empty()) {
                return Ok("No mappings provided.".into());
            }
            let mappings = match json_argument(&arguments, "mappings") {
                Some(Value::Array(items)) if !items.is_empty() => items,
                Some(Value::Object(items)) if !items.is_empty() => items.into_iter().map(|(_, item)| item).collect(),
                _ => return Ok(INVALID.into()),
            };
            let mut pairs = Vec::with_capacity(mappings.len());
            for (index, mapping) in mappings.iter().enumerate() {
                let id = |key: &str| {
                    mapping
                        .get(key)
                        .filter(|value| !value.is_null())
                        .map(|value| integer(&json!({ "id": value }), "id").unwrap_or(0))
                };
                let (Some(channel_id), Some(epg_channel_id)) = (id("channel_id"), id("epg_channel_id")) else {
                    return Ok(format!(
                        "Entry at index {index} is missing channel_id or epg_channel_id."
                    ));
                };
                pairs.push((channel_id, epg_channel_id));
            }

            let valid_channels: HashSet<i64> = db::table("channels")
                .filter(col("user_id").eq(user_id) & eligible() & col("epg_channel_id").is_null())
                .filter(col("id").is_in(pairs.iter().map(|(id, _)| *id).collect::<Vec<_>>()))
                .pluck::<i64>("id")
                .await?
                .into_iter()
                .collect();
            let valid_epg_channels: HashSet<i64> = db::table("epg_channels")
                .filter(col("user_id").eq(user_id) & col("epg_id").eq(epg_id))
                .filter(col("id").is_in(pairs.iter().map(|(_, id)| *id).collect::<Vec<_>>()))
                .pluck::<i64>("id")
                .await?
                .into_iter()
                .collect();

            let mut grouped: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
            let mut skipped = Vec::new();
            for (channel_id, epg_channel_id) in pairs {
                if !valid_channels.contains(&channel_id) {
                    skipped.push(format!(
                        "Channel #{channel_id} not found, already mapped, or not an eligible live TV channel - skipped."
                    ));
                } else if !valid_epg_channels.contains(&epg_channel_id) {
                    skipped.push(format!(
                        "EpgChannel #{epg_channel_id} is not in the selected EPG source - skipped (channel #{channel_id} left unmapped)."
                    ));
                } else {
                    grouped.entry(epg_channel_id).or_default().push(channel_id);
                }
            }
            if grouped.is_empty() {
                let mut lines = vec!["No valid mappings to apply.".to_owned()];
                if !skipped.is_empty() {
                    lines.push(String::new());
                    lines.extend(skipped);
                }
                return Ok(lines.join("\n"));
            }

            // Eloquent's `update()` stamps `updated_at`
            let now = fresh_timestamp().await?;
            let applied = db::transaction(async |_| {
                let mut applied = 0;
                for (epg_channel_id, channel_ids) in &grouped {
                    applied += db::table("channels")
                        .filter(col("id").is_in(channel_ids.clone()))
                        .filter(col("user_id").eq(user_id) & eligible() & col("epg_channel_id").is_null())
                        .update(
                            Values::new()
                                .set("epg_channel_id", *epg_channel_id)
                                .set("updated_at", now),
                        )
                        .await?;
                }
                Ok(applied)
            })
            .await?;

            let mut lines = vec![format!("Applied {applied} mapping(s) successfully.")];
            if !skipped.is_empty() {
                lines.push(String::new());
                lines.push("Skipped:".into());
                lines.extend(skipped);
            }
            lines.push(String::new());
            lines.push("Call epg_mapping_state to see the updated mapping state, or epg_channel_matcher to continue with the next batch.".into());
            Ok(lines.join("\n"))
        })
    }
}
