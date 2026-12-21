//! Merge Same ID and Unmerge Same ID (`PlaylistService::getMergeAction()`, `getUnmergeAction()`
//! with `MergeItems` and `UnmergeItems`): the merge form (`getMergeFormSchema()`), its repeater
//! items (shared with the Processing tab's Auto-Merge), and the queued Rust runs.

use std::collections::{BTreeMap, HashSet};

use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::{Value, json};

use crate::http::handlers::ui::resource::{Action, Choice, Field, Icon, toast};
use crate::jobs::{MergePlaylistChannels, MergePlaylistSeries, Unmerge};
use crate::models::{Group, Playlist, User};
use crate::playlist::channel_merge::Options;
use crate::support::lang;
use crate::support::settings::GeneralSettings;

/// `PRIORITY_ATTRIBUTES`: what the merge may rank a master by.
pub(crate) const PRIORITY_ATTRIBUTES: [(&str, &str); 6] = [
    ("playlist_priority", "📋 Source Priority (from failover list order)"),
    ("group_priority", "📁 Group Priority (from weights above)"),
    ("catchup_support", "⏪ Catch-up/Replay Support"),
    ("resolution", "📺 Resolution (requires stream analysis)"),
    ("codec", "🎬 Codec Preference (HEVC/H264)"),
    ("keyword_match", "🏷️ Keyword Match"),
];

/// The user's playlists to merge from, by name (`Playlist::where('user_id')->pluck('name', 'id')`).
pub(crate) async fn merge_playlist_choices(user_id: Option<i64>) -> laravel::Result<Vec<Choice>> {
    Ok(Playlist::query()
        .filter(Playlist::user_id.eq(user_id))
        .order_by(Playlist::id.asc())
        .get()
        .await?
        .into_iter()
        .map(|playlist| Choice::new(&playlist.id.to_string(), &playlist.name))
        .collect())
}

/// The user's Live groups to weigh, as "group (playlist)".
pub(crate) async fn merge_group_choices(user_id: Option<i64>) -> laravel::Result<Vec<Choice>> {
    let playlists: BTreeMap<i64, String> = Playlist::query()
        .filter(Playlist::user_id.eq(user_id))
        .get()
        .await?
        .into_iter()
        .map(|playlist| (playlist.id, playlist.name))
        .collect();
    Ok(Group::query()
        .filter(Group::user_id.eq(user_id.unwrap_or_default()) & Group::kind.eq("live"))
        .order_by(Group::id.asc())
        .get()
        .await?
        .into_iter()
        .map(|group| {
            let playlist = group
                .playlist_id
                .and_then(|id| playlists.get(&id))
                .map_or("", String::as_str);
            let label = format!("{} ({playlist})", group.name.unwrap_or_default());
            Choice::new(&group.id.to_string(), &label)
        })
        .collect())
}

/// A failover playlist (Filament's simple repeater's item).
#[laravel::input]
pub struct FailoverPlaylist {
    #[validate(required, label = "Failover Source")]
    pub(crate) playlist_failover_id: Option<String>,
}

/// A fallback alias group.
#[laravel::input]
pub struct AliasGroup {
    #[validate(required, label = "Group label")]
    pub(crate) label: Option<String>,
    pub(crate) aliases: Option<Vec<String>>,
}

/// A group's priority weight.
#[laravel::input]
pub struct GroupPriority {
    #[validate(required, label = "Group")]
    pub(crate) group_id: Option<String>,
    #[validate(required, min_value(1), max_value(1000), label = "Weight")]
    pub(crate) weight: Option<i64>,
}

/// A priority attribute.
#[laravel::input]
pub struct PriorityAttribute {
    #[validate(
        required,
        one_of([
            "playlist_priority",
            "group_priority",
            "catchup_support",
            "resolution",
            "codec",
            "keyword_match"
        ]),
        label = "Attribute"
    )]
    pub(crate) attribute: Option<String>,
}

/// The failover playlists as stored: their ids, in order (the simple repeater's flat list).
pub(crate) fn failover_playlists(items: &[FailoverPlaylist]) -> Value {
    items
        .iter()
        .filter_map(|item| item.playlist_failover_id.as_deref()?.parse::<i64>().ok())
        .map(Value::from)
        .collect()
}

/// The alias groups as stored.
pub(crate) fn alias_groups(items: &[AliasGroup]) -> Value {
    items
        .iter()
        .map(|item| json!({"label": item.label, "aliases": item.aliases.clone().unwrap_or_default()}))
        .collect()
}

/// The group weights as stored (`dehydrateStateUsing()`): those with a group, as numbers.
pub(crate) fn group_priorities(items: &[GroupPriority]) -> Value {
    items
        .iter()
        .filter_map(|item| {
            let group_id = item.group_id.as_deref()?.parse::<i64>().ok()?;
            Some(json!({"group_id": group_id, "weight": item.weight.unwrap_or_default()}))
        })
        .collect()
}

impl PriorityAttribute {
    /// The attribute picked.
    pub(crate) fn value(&self) -> Option<&str> {
        self.attribute.as_deref()
    }
}

/// The priority attributes as stored, in order (the simple repeater's flat list).
pub(crate) fn priority_attributes(items: &[PriorityAttribute]) -> Value {
    items
        .iter()
        .filter_map(|item| item.attribute.clone())
        .map(Value::from)
        .collect()
}

/// What a merge takes: live channels or VOD channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Content {
    Live,
    Vod,
    Series,
}

impl Content {
    fn r#type(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Vod => "vod",
            Self::Series => "series",
        }
    }
}

fn pairs(choices: &[Choice]) -> Vec<(String, String)> {
    choices
        .iter()
        .map(|choice| (choice.value.clone(), choice.label.clone()))
        .collect()
}

fn options(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
        .collect()
}

/// "Merge Same ID", posting to `url` (`getMergeAction()` with `getMergeFormSchema()`), with its
/// description. Its failover list starts with one card (the row's `failover_playlists` value).
pub async fn merge_action(
    user: &User,
    url: impl Into<String>,
    content: Content,
    description: &str,
) -> laravel::Result<Action> {
    let playlists = pairs(&merge_playlist_choices(Some(user.id)).await?);
    let series = content == Content::Series;
    let label = if series { "Merge Series" } else { "Merge Same ID" };
    let mut action = Action::post("merge", label, url)
        .icon(Icon::Shrink)
        .confirm(label, Some(description), "Merge now")
        .field(
            Field::select("playlist_id", "Preferred Source", playlists.clone())
                .column_span_full()
                .help("Select a source to prioritize as the master during the merge process."),
        )
        .field(
            Field::repeater(
                "failover_playlists",
                "Failover Sources",
                vec![Field::select("playlist_failover_id", "Failover Sources", playlists)],
                1,
            )
            .repeater_items(
                "Add failover source",
                &["playlist_failover_id"],
                "Failover Sources",
                BTreeMap::new(),
            )
            .reorderable()
            .column_span_full()
            .help("Select one or more sources to use as failovers."),
        );
    if content == Content::Vod {
        action = action.field(
            Field::select(
                "merge_key",
                "Merge key",
                options(&[("stream_id", "Stream ID"), ("tmdb_id", "TMDB ID")]),
            )
            .default("stream_id")
            .help("Use TMDB ID to merge the same movie across providers when stream IDs differ. Entries without a TMDB ID are skipped."),
        );
    }
    if content == Content::Live {
        action = action.field(
            Field::toggle("by_resolution", "Order by Resolution")
                .help("⚠️ IPTV WARNING: This will analyze each stream to determine resolution, which may cause rate limiting or blocking with IPTV providers. Only enable if your provider allows stream analysis."),
        );
    }
    action = action
        .field(if series {
            Field::toggle("deactivate_failover_channels", "Deactivate Failover Episodes")
                .help("When enabled, episodes that become failovers will be automatically disabled.")
        } else {
            Field::toggle("deactivate_failover_channels", "Deactivate Failover Channels")
                .help("When enabled, channels that become failovers will be automatically disabled.")
        })
        .field(
            Field::toggle("force_complete_remerge", "Force complete re-merge")
                .help("Re-evaluate ALL existing failover relationships, not just unmerged channels."),
        );
    // A series merge has no priority scoring
    if series {
        return Ok(action.rules_from::<MergeForm>());
    }
    if content == Content::Live {
        action = action
            .field(
                Field::toggle("prefer_catchup_as_primary", "Prefer catch-up channels as primary")
                    .help("When enabled, catch-up channels will be selected as the master when available."),
            )
            .field(
                Field::toggle("exclude_disabled_groups", "Exclude disabled groups from master selection")
                    .help("Channels from disabled groups will never be selected as master."),
            )
            .field(
                Field::toggle("fallback_name_matching_enabled", "Enable name or alias fallback")
                    .help("Only channels without a usable stream ID are matched by name or alias. Quality labels such as HD, FHD, UHD and 4K are not removed automatically to avoid merging SD and HD variants by accident."),
            )
            .field(
                Field::select(
                    "fallback_name_matching_mode",
                    "Fallback match mode",
                    options(&[
                        ("normalized_name", "Exact normalized name only"),
                        ("alias_rules", "Alias rules only"),
                        ("normalized_name_and_alias_rules", "Normalized name and alias rules"),
                    ]),
                )
                .default("normalized_name")
                .visible_when("fallback_name_matching_enabled"),
            )
            .field(
                Field::repeater(
                    "fallback_alias_rules",
                    "Fallback alias groups",
                    vec![
                        Field::text("label", "Group label")
                            .placeholder(r#"e.g. "BBC One variants""#),
                        Field::tags("aliases", "Aliases", &[]).placeholder(r#"e.g. "BBC One, BBC 1, BBC1, BBC One HD""#),
                    ],
                    2,
                )
                .repeater_items("Add", &["label"], "New", BTreeMap::new())
                .column_span_full()
                .visible_when("fallback_name_matching_enabled")
                .help("Add aliases that should deliberately merge together. Duplicate aliases across groups are ignored to avoid bridging groups."),
            );
    }
    action = action
        .field(
            Field::select(
                "prefer_codec",
                "Preferred Codec",
                options(&[
                    ("hevc", "HEVC / H.265 (smaller file size)"),
                    ("h264", "H.264 / AVC (better compatibility)"),
                ]),
            )
            .placeholder("No preference")
            .help("Prioritize channels with a specific video codec."),
        )
        .field(
            Field::tags("priority_keywords", "Priority Keywords", &[])
                .placeholder("Add keyword...")
                .help(
                    r#"Channels with these keywords in their name will be prioritized (e.g., "RAW", "LOCAL", "HD")."#,
                ),
        );
    if content == Content::Live {
        action = action.field(
            Field::repeater(
                "group_priorities",
                "Group Priority Weights",
                vec![
                    Field::select("group_id", "Group", pairs(&merge_group_choices(Some(user.id)).await?)),
                    Field::number("weight", "Weight", Some(1), Some(1000))
                        .help("1-1000, higher = more preferred"),
                ],
                2,
            )
            .repeater_items(
                "Add group priority",
                &["group_id"],
                "New",
                BTreeMap::from([("weight".to_owned(), json!(100))]),
            )
            .reorderable()
            .column_span_full()
            .help("Assign priority weights to specific groups. Higher weight = more preferred as master. Leave empty for default behavior."),
        );
    }
    let attributes: Vec<(String, String)> = PRIORITY_ATTRIBUTES
        .iter()
        .filter(|(value, _)| {
            content == Content::Live || ["playlist_priority", "codec", "keyword_match"].contains(value)
        })
        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
        .collect();
    Ok(action.field(
        Field::repeater(
            "priority_attributes",
            "Priority Order",
            vec![Field::select("attribute", "Attribute", attributes)],
            1,
        )
        .repeater_items("Add priority attribute", &["attribute"], "New", BTreeMap::new())
        .reorderable()
        .column_span_full()
        .help(
            "Drag to reorder priority attributes. First attribute has highest priority. Leave empty for default order.",
        ),
    )
    .rules_from::<MergeForm>())
}

/// The failover list's first, empty card (`defaultItems(1)`), for a row's values.
pub fn failover_default() -> Value {
    json!([{ "playlist_failover_id": null }])
}

/// What "Merge Same ID" posts.
#[laravel::input]
#[validate(anyone)]
pub struct MergeForm {
    #[validate(required, label = "Preferred Source")]
    playlist_id: String,
    #[validate(required, min_items(1), label = "Failover Sources")]
    failover_playlists: Vec<FailoverPlaylist>,
    // Required when sent (VOD's); the others merge by stream ID
    #[validate(required, one_of(["stream_id", "tmdb_id"]), label = "Merge key")]
    merge_key: Sometimes<Option<String>>,
    #[serde(default)]
    by_resolution: bool,
    #[serde(default)]
    deactivate_failover_channels: bool,
    #[serde(default)]
    force_complete_remerge: bool,
    #[serde(default)]
    prefer_catchup_as_primary: bool,
    #[serde(default)]
    exclude_disabled_groups: bool,
    #[serde(default)]
    fallback_name_matching_enabled: bool,
    #[validate(
        required,
        one_of(["normalized_name", "alias_rules", "normalized_name_and_alias_rules"]),
        label = "Fallback match mode"
    )]
    fallback_name_matching_mode: Sometimes<Option<String>>,
    #[serde(default)]
    fallback_alias_rules: Vec<AliasGroup>,
    prefer_codec: Option<String>,
    #[serde(default)]
    priority_keywords: Vec<String>,
    #[serde(default)]
    group_priorities: Vec<GroupPriority>,
    #[serde(default)]
    priority_attributes: Vec<PriorityAttribute>,
}

impl MergeForm {
    /// `PlaylistService::buildMergeWeightedConfig()`.
    fn weighted_config(&self) -> Option<Value> {
        let group_priorities = group_priorities(&self.group_priorities);
        let priority_attributes = priority_attributes(&self.priority_attributes);
        let prefer_codec = self.prefer_codec.clone().filter(|codec| !codec.is_empty());
        let weighted = !self.priority_keywords.is_empty()
            || prefer_codec.is_some()
            || self.exclude_disabled_groups
            || group_priorities.as_array().is_some_and(|list| !list.is_empty())
            || priority_attributes.as_array().is_some_and(|list| !list.is_empty());
        weighted.then(|| {
            json!({
                "priority_keywords": self.priority_keywords,
                "prefer_codec": prefer_codec,
                "exclude_disabled_groups": self.exclude_disabled_groups,
                "group_priorities": group_priorities,
                "priority_attributes": priority_attributes,
            })
        })
    }

    /// `PlaylistService::buildMergeFallbackConfig()`.
    fn fallback_config(&self) -> Option<Value> {
        self.fallback_name_matching_enabled.then(|| {
            json!({
                "enabled": true,
                "mode": self.fallback_name_matching_mode.present().and_then(|mode| mode.as_deref()).unwrap_or("normalized_name"),
                "alias_rules": alias_groups(&self.fallback_alias_rules),
            })
        })
    }
}

/// The user's playlist, by its posted id.
async fn playlist(user: &User, id: &str) -> laravel::Result<Playlist> {
    let id: i64 = id.parse().map_err(|_| laravel::abort(404))?;
    Playlist::query()
        .filter(Playlist::id.eq(id) & Playlist::user_id.eq(user.id))
        .first()
        .await?
        .or_abort(404)
}

/// "Merge Same ID" (`MergeItems` with `MergeChannels`): queues the Rust merge of the preferred
/// playlist with its failovers, in `group` only when one is given.
pub async fn merge(user: &User, form: &MergeForm, content: Content, group: Option<&Group>) -> laravel::Result<()> {
    let preferred = playlist(user, &form.playlist_id).await?;
    // The simple repeater's `distinct()`
    let mut seen = HashSet::new();
    for (index, item) in form.failover_playlists.iter().enumerate() {
        if let Some(id) = item.playlist_failover_id.as_deref()
            && !seen.insert(id.to_owned())
        {
            laravel::validation::invalid!(format!("failover_playlists.{index}.playlist_failover_id") => lang::trans(
                "The :attribute field has a duplicate value.",
                &[("attribute", &lang::get("Failover Sources"))],
            ));
        }
    }
    if content == Content::Series {
        // `MergeEpisodes::resolveMergePlaylistIds()`: the preferred playlist first, then the
        // failovers, each once
        let mut playlist_ids = vec![preferred.id];
        for item in &form.failover_playlists {
            if let Some(id) = item
                .playlist_failover_id
                .as_deref()
                .and_then(|id| id.parse::<i64>().ok())
                && !playlist_ids.contains(&id)
            {
                playlist_ids.push(id);
            }
        }
        MergePlaylistSeries {
            playlist_id: preferred.id,
            merge: crate::playlist::series_merge::Options {
                user_id: user.id,
                playlist_ids,
                deactivate_failover_episodes: form.deactivate_failover_channels,
                force_complete_remerge: form.force_complete_remerge,
            },
            timezone: Some(GeneralSettings::load().await?.timezone_name()),
            context: json!({ "sync_run_id": null, "user_id": user.id, "chain": null }),
        }
        .dispatch()
        .await?;
        return Ok(());
    }
    // `MergeChannels`' constructor: a TMDB ID key merges VOD only
    let merge_key = match (content, form.merge_key.present().and_then(|key| key.as_deref())) {
        (Content::Vod, Some("tmdb_id")) => "tmdb_id",
        _ => "stream_id",
    };
    let playlists = form
        .failover_playlists
        .iter()
        .map(|item| json!({ "playlist_failover_id": item.playlist_failover_id }))
        .collect();
    let options = Options {
        user_id: user.id,
        playlists,
        playlist_id: preferred.id,
        check_resolution: content == Content::Live && form.by_resolution,
        deactivate_failover_channels: form.deactivate_failover_channels,
        force_complete_remerge: form.force_complete_remerge,
        prefer_catchup_as_primary: content == Content::Live && form.prefer_catchup_as_primary,
        group_id: group.map(|group| group.id),
        weighted_config: form.weighted_config(),
        new_channels_only: None,
        regex_patterns: None,
        fallback_merge_config: if content == Content::Live {
            form.fallback_config()
        } else {
            None
        },
        content_type: content.r#type().to_owned(),
        merge_key: merge_key.to_owned(),
        scrubber_aware_master_selection: false,
    };
    MergePlaylistChannels {
        playlist_id: preferred.id,
        merges: vec![options],
        timezone: Some(GeneralSettings::load().await?.timezone_name()),
        context: json!({ "sync_run_id": null, "user_id": user.id, "chain": null }),
    }
    .dispatch()
    .await?;
    Ok(())
}

/// "Unmerge Same ID" for a group, posting to `url`.
pub fn unmerge_group_action(url: impl Into<String>) -> Action {
    Action::post("unmerge", "Unmerge Same ID", url)
        .icon(Icon::Undo2)
        .confirm(
            "Unmerge Same ID",
            Some("Unmerge all channels with the same ID in this group, removing all failover relationships."),
            "Unmerge now",
        )
        .field(
            Field::toggle("reactivate_channels", "Reactivate disabled channels")
                .help("Enable channels that were previously disabled during merge."),
        )
}

/// What "Unmerge Same ID" posts.
#[laravel::input]
#[validate(anyone)]
pub struct UnmergeForm {
    #[serde(default)]
    reactivate_channels: bool,
}

/// "Unmerge Same ID" for a group (`UnmergeItems` with `UnmergeChannels`): queues the Rust run.
pub async fn unmerge_group(user: &User, form: &UnmergeForm, group: &Group) -> laravel::Result<()> {
    Unmerge {
        options: crate::playlist::unmerge::Options {
            kind: crate::playlist::unmerge::Kind::Channels,
            user_id: user.id,
            playlist_id: None,
            group_id: Some(group.id),
            reactivate: form.reactivate_channels,
        },
        timezone: Some(GeneralSettings::load().await?.timezone_name()),
        context: json!({
            "job": "App\\Jobs\\UnmergeChannels",
            "user_id": user.id,
            "playlist_id": null,
            "group_id": group.id,
        }),
    }
    .dispatch()
    .await?;
    Ok(())
}

/// "Unmerge Same ID" (or "Unmerge Series") for a playlist, or every one (`getUnmergeAction()`),
/// posting to `url`.
pub async fn unmerge_action(user: &User, url: impl Into<String>, content: Content) -> laravel::Result<Action> {
    let playlists: Vec<(String, String)> = Playlist::query()
        .filter(Playlist::user_id.eq(user.id))
        .get()
        .await?
        .into_iter()
        .map(|playlist| (playlist.id.to_string(), playlist.name))
        .collect();
    if content == Content::Series {
        return Ok(Action::post("unmerge", "Unmerge Series", url)
            .icon(Icon::Undo2)
            .confirm(
                "Unmerge Series",
                Some(&lang::get(
                    "Unmerge all series and episodes, removing all failover relationships.",
                )),
                "Unmerge now",
            )
            .field(
                Field::select("playlist_id", "Unmerge Source Episodes", playlists)
                    .help("Source to unmerge episodes from (or leave empty to unmerge all)."),
            )
            .field(
                Field::toggle("reactivate_channels", "Reactivate disabled episodes")
                    .help("Enable episodes that were previously disabled during merge."),
            ));
    }
    Ok(Action::post("unmerge", "Unmerge Same ID", url)
        .icon(Icon::Undo2)
        .confirm(
            "Unmerge Same ID",
            Some("Unmerge all channels with the same ID, removing all failover relationships."),
            "Unmerge now",
        )
        .field(
            Field::select("playlist_id", "Unmerge Source", playlists)
                .help("Source to unmerge channels from (or leave empty to unmerge all)."),
        )
        .field(
            Field::toggle("reactivate_channels", "Reactivate disabled channels")
                .help("Enable channels that were previously disabled during merge."),
        ))
}

/// What the playlist "Unmerge Same ID" posts.
#[laravel::input]
#[validate(anyone)]
pub struct UnmergePlaylistForm {
    playlist_id: Option<String>,
    #[serde(default)]
    reactivate_channels: bool,
}

/// "Unmerge Same ID" for a playlist, or every one of the user's (`UnmergeItems` with
/// `UnmergeChannels`, or `UnmergeEpisodes` for series): queues the Rust run.
pub async fn unmerge(user: &User, form: &UnmergePlaylistForm, content: Content) -> laravel::Result<()> {
    let series = content == Content::Series;
    let playlist_id = match form.playlist_id.as_deref().filter(|id| !id.is_empty()) {
        Some(id) => Some(playlist(user, id).await?.id),
        None => None,
    };
    let context = if series {
        json!({ "job": "App\\Jobs\\UnmergeEpisodes", "user_id": user.id, "playlist_id": playlist_id })
    } else {
        json!({
            "job": "App\\Jobs\\UnmergeChannels",
            "user_id": user.id,
            "playlist_id": playlist_id,
            "group_id": null,
        })
    };
    Unmerge {
        options: crate::playlist::unmerge::Options {
            kind: if series {
                crate::playlist::unmerge::Kind::Episodes
            } else {
                crate::playlist::unmerge::Kind::Channels
            },
            user_id: user.id,
            playlist_id,
            group_id: None,
            reactivate: form.reactivate_channels,
        },
        timezone: Some(GeneralSettings::load().await?.timezone_name()),
        context,
    }
    .dispatch()
    .await?;
    Ok(())
}

/// "Channel merge started" or "Channel unmerge started", for a group.
pub fn group_started(unmerge: bool) -> laravel::Result<()> {
    if unmerge {
        toast(
            "success",
            "Channel unmerge started",
            Some(&lang::get(
                "Unmerging channels for this group in the background. You will be notified once the process is complete.",
            )),
        )
    } else {
        toast(
            "success",
            "Channel merge started",
            Some(&lang::get(
                "Merging channels in the background for this group only. You will be notified once the process is complete.",
            )),
        )
    }
}
