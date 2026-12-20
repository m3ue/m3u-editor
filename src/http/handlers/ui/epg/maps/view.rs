//! An EPG map's page (`ViewEpgMap`): its last mapping run, Build or Rebuild Candidates (and
//! Reset Candidates while a build runs), and its two tables: the candidate review
//! (`CandidatesRelationManager`: apply a channel's top match, change it to an alternative or
//! any of the EPG's channels, or skip it) and the channels it maps
//! (`MappedChannelsRelationManager`, with Unmap).

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::{Value, json};

use super::find;
use crate::epg::map_review::{self, Changed};
use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp, since, status_label};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, Row, Table, TableFilter, TableQuery, TableTab, Tone, Variant, toast,
};
use crate::models::{Channel, EpgChannel, EpgMap, EpgMapCandidate, Group, User};
use crate::playlist::output::epg as epg_output;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, lang};

/// The candidate statuses, as their tabs list them (`EpgMapCandidateStatus::cases()`).
const STATUSES: [(&str, &str, Icon, Tone); 4] = [
    ("pending", "Pending", Icon::Clock, Tone::Gray),
    ("applied", "Applied", Icon::CircleCheck, Tone::Success),
    ("skipped", "Skipped", Icon::CircleMinus, Tone::Warning),
    ("stale", "Stale", Icon::TriangleAlert, Tone::Danger),
];

const CANDIDATE_SEARCHABLE: &[&str] = &["original_name", "top_matched_value"];
const CANDIDATE_SORTABLE: &[&str] = &["original_name", "top_confidence", "status"];
const MAPPED_SORTABLE: &[&str] = &["title"];

#[derive(Page)]
#[page("epg-maps/Show")]
pub struct Show {
    map: MapSummary,
    actions: Vec<Action>,
    /// Which table shows: `candidates` or `mapped`.
    relation: String,
    candidate_count: i64,
    mapped_count: i64,
    table: Table,
}

/// The last mapping run (`infolist()`) and the candidate build.
#[typescript]
#[derive(Serialize)]
pub struct MapSummary {
    id: i64,
    name: String,
    status: String,
    /// "In progress - 40%", or "Complete".
    progress: String,
    /// "3 hours ago", or none before the first run.
    mapped_at: Option<String>,
    total_channel_count: Option<i64>,
    current_mapped_count: Option<i64>,
    channel_count: i64,
    mapped_count: i64,
    r#override: bool,
    recurring: bool,
    errors: Option<String>,
    /// A candidate build's progress, while one runs.
    building: Option<f64>,
    /// `getSubheading()`.
    subheading: Option<String>,
    /// A run or a build is going: the page polls every 3 seconds, else every 10.
    active: bool,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct ReviewQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    #[serde(rename = "activeTab")]
    active_tab: Option<String>,
    automatic_match: Option<String>,
    is_exact: Option<String>,
    has_alternatives: Option<String>,
}

impl ReviewQuery {
    fn table(&self) -> TableQuery {
        TableQuery {
            search: self.search.clone(),
            sort: self.sort.clone(),
            direction: self.direction,
            page: self.page,
        }
    }
}

/// The candidate review.
pub async fn show(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<ReviewQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let map = find(&user, id).await?;
    let reviewable = map_review::reviewable(&map, user.id).await?;
    let table = candidates_table(&map, &query, reviewable).await?;
    page(&map, reviewable, "candidates", table).await
}

/// The mapped channels.
pub async fn mapped(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let map = find(&user, id).await?;
    let reviewable = map_review::reviewable(&map, user.id).await?;
    let table = mapped_table(&map, &query, reviewable).await?;
    page(&map, reviewable, "mapped", table).await
}

async fn page(map: &EpgMap, reviewable: bool, relation: &str, table: Table) -> laravel::Result<laravel::inertia::Page> {
    let candidate_count = EpgMapCandidate::query()
        .filter(EpgMapCandidate::epg_map_id.eq(map.id))
        .count()
        .await? as i64;
    let mapped_count = mapped_channels(map).count().await? as i64;
    Ok(Show {
        map: summary(map).await?,
        actions: header_actions(map, reviewable, candidate_count > 0),
        relation: relation.to_owned(),
        candidate_count,
        mapped_count,
        table,
    }
    .render())
}

async fn summary(map: &EpgMap) -> laravel::Result<MapSummary> {
    let now = Timestamp::now();
    let timezone = app_time::timezone(Some(&GeneralSettings::load().await?.timezone_name()));
    let running = matches!(map.status.as_str(), "processing" | "pending");
    let subheading = if map.candidates_building {
        Some(lang::get(
            "Building candidate review - please wait, this page will refresh automatically.",
        ))
    } else {
        map.candidates_built_at
            .map(|at| lang::trans("Candidates last built :when.", &[("when", &since(at, now, &timezone))]))
    };
    Ok(MapSummary {
        id: map.id,
        name: map.name.clone(),
        status: status_label(&map.status),
        progress: if running {
            lang::trans("In progress - :pct%", &[("pct", &map.progress.round())])
        } else {
            lang::get("Complete")
        },
        mapped_at: map.mapped_at.map(|at| since(at, now, &timezone)),
        total_channel_count: map.total_channel_count,
        current_mapped_count: map.current_mapped_count,
        channel_count: i64::from(map.channel_count),
        mapped_count: i64::from(map.mapped_count),
        r#override: map.r#override,
        recurring: map.recurring,
        errors: map.errors.clone().filter(|errors| !errors.trim().is_empty()),
        building: map
            .candidates_building
            .then(|| map.candidates_progress.clamp(0.0, 100.0).trunc()),
        subheading,
        active: map.candidates_building || running,
    })
}

/// `getHeaderActions()`: Build (or Rebuild) Candidates for the map's reviewer, and Reset
/// Candidates while a build runs.
fn header_actions(map: &EpgMap, reviewable: bool, built: bool) -> Vec<Action> {
    let path = format!("/epg-maps/{}", map.id);
    let mut actions = Vec::new();
    if reviewable {
        let (label, icon) = if map.candidates_building {
            ("Building…", Icon::RefreshCw)
        } else if built {
            ("Rebuild Candidates", Icon::RefreshCw)
        } else {
            ("Build Candidates", Icon::Search)
        };
        let description = if built {
            "Rebuild the candidate list for this EPG map? This will replace any previously built candidate list."
        } else {
            "Score every unresolved channel against the selected EPG source and store the top candidates for review. This runs in the background and replaces any previously built candidate list."
        };
        let mut build = Action::post("build", label, format!("{path}/candidates/build"))
            .icon(icon)
            .confirm(label, Some(description), "Yes, build candidate list");
        if !built {
            build = build.variant(Variant::Default);
        }
        build.disabled = map.candidates_building;
        actions.push(build);
    }
    if map.candidates_building {
        actions.push(
            Action::post("reset", "Reset Candidates", format!("{path}/candidates/reset"))
                .icon(Icon::Undo2)
                .confirm(
                    "Reset Candidates",
                    Some("Clear the processing state and candidate list for this EPG map? This cannot be undone."),
                    "Yes, clear and reset",
                ),
        );
    }
    actions
}

/// `CandidatesRelationManager::table()`.
async fn candidates_table(map: &EpgMap, query: &ReviewQuery, reviewable: bool) -> laravel::Result<Table> {
    let scope = || EpgMapCandidate::query().filter(EpgMapCandidate::epg_map_id.eq(map.id));
    let mut tabs = Vec::new();
    for (status, label, icon, _) in STATUSES {
        let count = scope().filter(EpgMapCandidate::status.eq(status)).count().await? as i64;
        tabs.push(TableTab::new(status, label, Some(icon), Some(count)));
    }
    tabs.push(TableTab::new(
        "all",
        "All",
        Some(Icon::LayoutGrid),
        Some(scope().count().await? as i64),
    ));
    let active_tab = query
        .active_tab
        .clone()
        .filter(|tab| tabs.iter().any(|offered| &offered.name == tab))
        .unwrap_or_else(|| "pending".to_owned());

    let yes_no = || vec![Choice::new("1", "Yes"), Choice::new("0", "No")];
    let filters = vec![
        TableFilter::new(
            "automatic_match",
            "Automatic match",
            yes_no(),
            query.automatic_match.clone(),
        ),
        TableFilter::new("is_exact", "Exact normalized", yes_no(), query.is_exact.clone()),
        TableFilter::new(
            "has_alternatives",
            "Has alternatives",
            yes_no(),
            query.has_alternatives.clone(),
        ),
    ];
    let picked = |name: &str| {
        filters
            .iter()
            .find(|filter| filter.name == name)
            .and_then(|filter| filter.value.as_deref())
            .map(|value| value == "1")
    };

    let mut records = scope().order_by(EpgMapCandidate::top_confidence.desc());
    if active_tab != "all" {
        records = records.filter(EpgMapCandidate::status.eq(active_tab.clone()));
    }
    if let Some(automatic) = picked("automatic_match") {
        records = records.filter(EpgMapCandidate::automatic_match.eq(automatic));
    }
    if let Some(exact) = picked("is_exact") {
        records = records.filter(EpgMapCandidate::is_exact.eq(exact));
    }
    match picked("has_alternatives") {
        Some(true) => records = records.filter(col("alternatives").is_not_null()),
        Some(false) => records = records.filter(col("alternatives").is_null()),
        None => {}
    }
    let (candidates, sort, pagination) =
        resource::paginate(records, &query.table(), CANDIDATE_SEARCHABLE, CANDIDATE_SORTABLE, "id").await?;

    let epg_names = top_epg_names(&candidates).await?;
    let now = Timestamp::now();
    let timezone = app_time::timezone(Some(&GeneralSettings::load().await?.timezone_name()));
    let path = format!("/epg-maps/{}", map.id);
    let mut confidence_tones: Vec<(String, Tone)> = Vec::new();
    let rows = candidates
        .iter()
        .map(|candidate| {
            let confidence = format!("{}%", candidate.top_confidence);
            let tone = match candidate.top_confidence {
                80.. => Tone::Success,
                60..=79 => Tone::Warning,
                _ => Tone::Gray,
            };
            if !confidence_tones.iter().any(|(value, _)| *value == confidence) {
                confidence_tones.push((confidence.clone(), tone));
            }
            let alternatives = candidate.alternatives.as_ref().map_or(0, |list| list.0.len());
            let pending = candidate.status == "pending";
            let mut offered = Vec::new();
            if reviewable && pending && candidate.epg_channel_id.is_some() {
                offered.push("apply");
                if alternatives > 0 {
                    offered.push("change");
                }
            }
            if reviewable && pending {
                offered.push("skip");
            }
            let label = STATUSES
                .iter()
                .find(|(status, ..)| *status == candidate.status)
                .map_or(candidate.status.clone(), |(_, label, ..)| (*label).to_owned());
            let mut row = Row::new(candidate.id.to_string())
                .cell("original_name", candidate.original_name.clone())
                .cell("top_matched_value", candidate.top_matched_value.clone())
                .cell("top_confidence", confidence)
                .cell("top_reason", candidate.top_reason.clone())
                .cell("is_exact", candidate.is_exact)
                .cell("automatic_match", candidate.automatic_match)
                .cell("alternatives", alternatives.to_string())
                .cell("status", label)
                .cell("applied_at", candidate.applied_at.map(|at| since(at, now, &timezone)))
                .actions(&offered);
            if !candidate.normalized_name.is_empty() {
                row = row.description("original_name", candidate.normalized_name.clone());
            }
            if !candidate.top_normalized_value.is_empty() {
                row = row.description("top_matched_value", candidate.top_normalized_value.clone());
            }
            if offered.contains(&"apply") {
                let epg = Some(candidate.top_matched_value.clone())
                    .filter(|value| !value.is_empty())
                    .or_else(|| candidate.epg_channel_id.and_then(|id| epg_names.get(&id).cloned()))
                    .unwrap_or_else(|| lang::get("the matched EPG channel"));
                let description = lang::trans(
                    "Set :channel to :epg?",
                    &[("channel", &candidate.original_name), ("epg", &epg)],
                );
                row = row.action(apply_action(&path).confirm("Apply", Some(&description), "Confirm"));
            }
            if offered.contains(&"change") {
                row = row
                    .action(change_action(&path, map.id, candidate))
                    .value("epg_channel_id", candidate.epg_channel_id.map(|id| id.to_string()))
                    .value("manual_epg_channel_id", json!([]));
            }
            if offered.contains(&"skip") {
                let description = lang::trans(
                    "Mark :channel as skipped? You can build candidates again later if needed.",
                    &[("channel", &candidate.original_name)],
                );
                row = row.action(skip_action(&path).confirm("Skip", Some(&description), "Confirm"));
            }
            row
        })
        .collect();

    let tone_refs: Vec<(&str, Tone)> = confidence_tones
        .iter()
        .map(|(value, tone)| (value.as_str(), *tone))
        .collect();
    let status_tones: Vec<(&str, Tone)> = STATUSES.iter().map(|(_, label, _, tone)| (*label, *tone)).collect();
    let columns = vec![
        Column::text("original_name", "Channel").sortable(),
        Column::text("top_matched_value", "Matched EPG value").toggleable(),
        Column::badge("top_confidence", "Confidence")
            .sortable()
            .colors(&tone_refs),
        Column::text("top_reason", "Reason").toggleable(),
        Column::boolean("is_exact", "Exact").toggleable(),
        Column::boolean("automatic_match", "Auto match").toggleable(),
        Column::badge("alternatives", "Alternatives"),
        Column::badge("status", "Status").sortable().colors(&status_tones),
        Column::text("applied_at", "Applied").toggleable(),
    ];
    let bulk_actions = if reviewable {
        vec![
            Action::post("apply", "Apply top candidate", format!("{path}/candidates/apply"))
                .icon(Icon::Check)
                .confirm(
                    "Apply top candidate",
                    Some("Apply the top-ranked EPG channel to every selected channel. Existing mappings are never overwritten."),
                    "Confirm",
                ),
            Action::post("skip", "Mark as skipped", format!("{path}/candidates/skip"))
                .icon(Icon::X)
                .confirm("Mark as skipped", None, "Confirm"),
            Action::delete("delete", "Delete selected", format!("{path}/candidates"))
                .icon(Icon::Trash2)
                .variant(Variant::Destructive)
                .confirm(
                    "Delete selected",
                    Some("Are you sure you would like to do this?"),
                    "Delete",
                ),
        ]
    } else {
        Vec::new()
    };
    Ok(Table {
        tabs,
        active_tab: Some(active_tab),
        columns,
        rows,
        search: query.search.clone().filter(|search| !search.trim().is_empty()),
        searchable: true,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![
            apply_action(&path),
            placeholder_change_action(&path),
            skip_action(&path),
        ],
        bulk_actions,
        empty: "No candidates".to_owned(),
        record_action: Some("none".to_owned()),
        poll: None,
        select_all: None,
        filters,
    })
}

/// The top candidates' EPG channels' names (`epgChannel?->display_name ?: name`), for an apply
/// confirmation whose candidate has no matched value.
async fn top_epg_names(candidates: &[EpgMapCandidate]) -> laravel::Result<BTreeMap<i64, String>> {
    let ids: Vec<i64> = candidates
        .iter()
        .filter(|candidate| candidate.top_matched_value.is_empty())
        .filter_map(|candidate| candidate.epg_channel_id)
        .collect();
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    Ok(EpgChannel::query()
        .filter(EpgChannel::id.is_in(ids))
        .get()
        .await?
        .into_iter()
        .map(|channel| {
            let name = channel
                .display_name
                .filter(|name| !name.is_empty())
                .unwrap_or(channel.name);
            (channel.id, name)
        })
        .collect())
}

fn apply_action(path: &str) -> Action {
    Action::post("apply", "Apply", format!("{path}/candidates/{{key}}/apply"))
        .icon(Icon::Check)
        .variant(Variant::Default)
}

fn skip_action(path: &str) -> Action {
    Action::post("skip", "Skip", format!("{path}/candidates/{{key}}/skip")).icon(Icon::X)
}

/// The Change action as the table lists it; each row draws its own (`change_action`).
fn placeholder_change_action(path: &str) -> Action {
    Action::post("change", "Change", format!("{path}/candidates/{{key}}/change")).icon(Icon::RefreshCw)
}

/// `alternativeSchema()`: the candidate's top match and alternatives, or any of the EPG's
/// channels searched by name.
fn change_action(path: &str, map_id: i64, candidate: &EpgMapCandidate) -> Action {
    let top = json!({
        "epg_channel_id": candidate.epg_channel_id,
        "display_name": candidate.top_matched_value,
        "confidence": candidate.top_confidence,
        "reason": candidate.top_reason,
    });
    let alternatives = candidate
        .alternatives
        .as_ref()
        .map(|list| list.0.clone())
        .unwrap_or_default();
    let mut options: Vec<(String, String)> = Vec::new();
    for offered in std::iter::once(top).chain(alternatives) {
        let id = match offered.get("epg_channel_id") {
            Some(Value::Number(number)) => number.to_string(),
            Some(Value::String(text)) if !text.is_empty() => text.clone(),
            _ => continue,
        };
        if options.iter().any(|(value, _)| *value == id) {
            continue;
        }
        let name = match offered.get("display_name") {
            Some(Value::String(name)) if !name.is_empty() => name.clone(),
            _ => lang::get("(no name)"),
        };
        let text = |key: &str| match offered.get(key) {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        let label = lang::trans(
            ":name - :confidence% - :reason",
            &[
                ("name", &name),
                ("confidence", &text("confidence")),
                ("reason", &text("reason")),
            ],
        );
        options.push((id, label));
    }
    Action::post("change", "Change", format!("{path}/candidates/{}/change", candidate.id))
        .icon(Icon::RefreshCw)
        .confirm(&candidate.original_name, None, "Apply selected candidate")
        .field(
            Field::select("epg_channel_id", "Suggested Matches", options)
                .sets_on_change(None, &[("manual_epg_channel_id", json!([]))]),
        )
        .field(
            Field::search_select(
                "manual_epg_channel_id",
                "EPG Channel",
                format!("/epg-maps/{map_id}/epg-channels"),
                &[],
                BTreeMap::new(),
            )
            .single()
            .placeholder("Search by name, display name, or channel ID…")
            .help("Search the EPG source directly. Selecting a channel here clears the suggestion above.")
            .sets_on_change(None, &[("epg_channel_id", json!(""))]),
        )
}

/// The map's channels that have an EPG channel (`mappedChannels()`): its user's, on its
/// playlist, eligible for mapping, and in its channels or groups when it names some.
fn mapped_channels(map: &EpgMap) -> laravel::db::Builder<Channel> {
    let mut query = Channel::query().filter(
        Channel::user_id.eq(map.user_id)
            & col("is_vod").eq(false)
            & Channel::epg_map_enabled.eq(true)
            & Channel::epg_channel_id.is_not_null(),
    );
    query = match map.playlist_id {
        Some(playlist_id) => query.filter(col("playlist_id").eq(playlist_id)),
        None => query.filter(Channel::id.eq(-1)),
    };
    if let Some(channels) = crate::epg::mapping::map_ids(&map.channels) {
        query = query.filter(Channel::id.is_in(channels));
    } else if let Some(groups) = crate::epg::mapping::map_ids(&map.group_ids) {
        query = query.filter(col("group_id").is_in(groups));
    }
    query
}

/// `MappedChannelsRelationManager::table()`.
async fn mapped_table(map: &EpgMap, query: &TableQuery, reviewable: bool) -> laravel::Result<Table> {
    let mut records = mapped_channels(map).order_by(col("title").asc());
    if let Some(search) = query.search() {
        // The channel's names, or its EPG channel's (`orWhereHas('epgChannel', ...)`)
        let epg_channels: Vec<i64> = EpgChannel::query()
            .filter(
                EpgChannel::user_id.eq(map.user_id)
                    & db::any([
                        col("name").contains(search),
                        col("display_name").contains(search),
                        col("channel_id").contains(search),
                    ]),
            )
            .pluck(EpgChannel::id)
            .await?;
        records = records.filter(db::any([
            col("title").contains(search),
            col("title_custom").contains(search),
            col("name").contains(search),
            col("name_custom").contains(search),
            Channel::epg_channel_id.is_in(epg_channels),
        ]));
    }
    let (channels, sort, pagination) = resource::paginate(records, query, &[], MAPPED_SORTABLE, "id").await?;

    let epg_ids: Vec<i64> = channels.iter().filter_map(|channel| channel.epg_channel_id).collect();
    let epg_channels: BTreeMap<i64, EpgChannel> = EpgChannel::query()
        .filter(EpgChannel::id.is_in(epg_ids))
        .get()
        .await?
        .into_iter()
        .map(|channel| (channel.id, channel))
        .collect();
    let group_ids: Vec<i64> = channels.iter().filter_map(|channel| channel.group_id).collect();
    let groups: BTreeMap<i64, String> = Group::query()
        .filter(Group::id.is_in(group_ids))
        .get()
        .await?
        .into_iter()
        .map(|group| (group.id, group.name.unwrap_or_default()))
        .collect();

    let rows = channels
        .iter()
        .map(|channel| {
            let title = channel
                .title_custom
                .clone()
                .filter(|title| !title.is_empty())
                .or_else(|| channel.title.clone())
                .unwrap_or_default();
            let epg = channel.epg_channel_id.and_then(|id| epg_channels.get(&id));
            let epg_name = epg.map(|epg| {
                epg.display_name
                    .clone()
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| epg.name.clone())
            });
            let mut row = Row::new(channel.id.to_string())
                .cell("title", title.clone())
                .cell(
                    "epg_channel",
                    epg_name.unwrap_or_else(|| lang::get("EPG channel no longer available")),
                )
                .cell("group", channel.group_id.and_then(|id| groups.get(&id).cloned()))
                .actions(if reviewable { &["unmap"] } else { &[] });
            if let Some(channel_id) = epg.and_then(|epg| epg.channel_id.clone()).filter(|id| !id.is_empty()) {
                row = row.description("epg_channel", channel_id);
            }
            if reviewable {
                let description = lang::trans("Clear the EPG mapping for :channel?", &[("channel", &title)]);
                row = row.action(unmap_action(map.id).confirm("Unmap", Some(&description), "Confirm"));
            }
            row
        })
        .collect();

    Ok(Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("title", "Channel").sortable(),
            Column::text("epg_channel", "Mapped EPG channel"),
            Column::text("group", "Group").toggleable(),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![unmap_action(map.id)],
        bulk_actions: if reviewable {
            vec![
                Action::post("unmap", "Unmap selected", format!("/epg-maps/{}/mapped/unmap", map.id))
                    .icon(Icon::X)
                    .confirm(
                        "Unmap selected",
                        Some("Clear the EPG mapping for the selected channels?"),
                        "Confirm",
                    ),
            ]
        } else {
            Vec::new()
        },
        empty: "No mapped channels".to_owned(),
        record_action: Some("none".to_owned()),
        poll: None,
        select_all: None,
        filters: Vec::new(),
    })
}

fn unmap_action(map_id: i64) -> Action {
    Action::post("unmap", "Unmap", format!("/epg-maps/{map_id}/mapped/{{key}}/unmap"))
        .icon(Icon::X)
        .icon_only()
}

/// The map, when the user may review it (`canReview()`).
async fn reviewed(user: &User, id: i64) -> laravel::Result<EpgMap> {
    let map = find(user, id).await?;
    laravel::abort_unless(map_review::reviewable(&map, user.id).await?, 403)?;
    Ok(map)
}

fn ids(keys: &[String]) -> Vec<i64> {
    keys.iter().filter_map(|key| key.parse().ok()).collect()
}

/// "Build Candidates".
pub async fn build(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let map = reviewed(&user, id).await?;
    laravel::abort_if(map.candidates_building, 403)?;
    map_review::build(&map, fresh_timestamp().await?).await?;
    toast(
        "success",
        "Candidate review is being prepared",
        Some(&lang::get(
            "Channels are being scored in the background. This page will refresh automatically when the list is ready.",
        )),
    )?;
    Ok(Redirect::back())
}

/// "Reset Candidates", back to the candidate review.
pub async fn reset(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let map = find(&user, id).await?;
    map_review::reset(&map, fresh_timestamp().await?).await?;
    toast(
        "success",
        "Candidate review reset",
        Some(&lang::get(
            "The candidate list has been cleared. You can rebuild it at any time.",
        )),
    )?;
    Ok(Redirect::to(format!("/epg-maps/{}", map.id)))
}

/// A candidate's "Apply".
pub async fn apply(
    user: Authenticated<User>,
    Params((id, candidate)): Params<(i64, i64)>,
) -> laravel::Result<Redirect> {
    let map = reviewed(&user, id).await?;
    let Some(found) = EpgMapCandidate::query()
        .filter(EpgMapCandidate::epg_map_id.eq(map.id) & EpgMapCandidate::id.eq(candidate))
        .first()
        .await?
    else {
        return Err(laravel::abort(404));
    };
    if found.epg_channel_id.is_some() {
        map_review::apply(&map, &[found.id], fresh_timestamp().await?).await?;
        mapped_toast(&found.original_name)?;
    }
    Ok(Redirect::back())
}

fn mapped_toast(channel: &str) -> laravel::Result<()> {
    toast(
        "success",
        "Mapping applied",
        Some(&lang::trans(":channel mapped.", &[("channel", &channel)])),
    )
}

/// "Apply top candidate" on the selected rows.
pub async fn apply_selected(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let map = reviewed(&user, id).await?;
    let applied = map_review::apply(&map, &ids(&input.keys), fresh_timestamp().await?).await?;
    if applied == 0 {
        toast(
            "warning",
            "Nothing to apply",
            Some(&lang::get("Only pending rows with a top candidate are eligible.")),
        )?;
    } else {
        let message = lang::choice(
            ":count mapping applied.|:count mappings applied.",
            applied as i64,
            &[("count", &applied)],
        );
        toast("success", &message, None)?;
    }
    Ok(Redirect::back())
}

/// A candidate's "Skip".
pub async fn skip(user: Authenticated<User>, Params((id, candidate)): Params<(i64, i64)>) -> laravel::Result<Redirect> {
    let map = reviewed(&user, id).await?;
    map_review::skip(&map, &[candidate], fresh_timestamp().await?).await?;
    Ok(Redirect::back())
}

/// "Mark as skipped" on the selected rows.
pub async fn skip_selected(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let map = reviewed(&user, id).await?;
    let skipped = map_review::skip(&map, &ids(&input.keys), fresh_timestamp().await?).await?;
    if skipped > 0 {
        let message = lang::choice(
            ":count row marked skipped.|:count rows marked skipped.",
            skipped as i64,
            &[("count", &skipped)],
        );
        toast("success", &message, None)?;
    }
    Ok(Redirect::back())
}

/// "Delete selected" candidates.
pub async fn destroy_selected(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let map = reviewed(&user, id).await?;
    EpgMapCandidate::query()
        .filter(EpgMapCandidate::epg_map_id.eq(map.id) & EpgMapCandidate::id.is_in(ids(&input.keys)))
        .delete()
        .await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// What "Change" posts: a suggested match, or a channel searched for by hand.
#[laravel::input]
#[validate(anyone)]
pub struct ChangeForm {
    epg_channel_id: Option<String>,
    #[serde(default)]
    manual_epg_channel_id: Vec<String>,
}

/// A candidate's "Change" (`applyAlternative()`): nothing happens without a pick.
pub async fn change(
    user: Authenticated<User>,
    Params((id, candidate)): Params<(i64, i64)>,
    Valid(input): Valid<ChangeForm>,
) -> laravel::Result<Redirect> {
    let map = reviewed(&user, id).await?;
    let manual = input.manual_epg_channel_id.first().filter(|id| !id.is_empty());
    let epg_channel_id: i64 = manual
        .or(input.epg_channel_id.as_ref())
        .and_then(|id| id.trim().parse().ok())
        .unwrap_or(0);
    if epg_channel_id <= 0 {
        return Ok(Redirect::back());
    }
    let name = EpgMapCandidate::query()
        .filter(EpgMapCandidate::epg_map_id.eq(map.id) & EpgMapCandidate::id.eq(candidate))
        .value(EpgMapCandidate::original_name)
        .await?
        .or_abort(404)?;
    let changed = map_review::change(
        &map,
        candidate,
        epg_channel_id,
        manual.is_some(),
        fresh_timestamp().await?,
    )
    .await?;
    match changed {
        Changed::InvalidSelection => toast(
            "error",
            "Invalid selection",
            Some(&lang::get("That EPG channel could not be found.")),
        )?,
        Changed::InvalidCandidate => toast(
            "error",
            "Invalid candidate",
            Some(&lang::get("That EPG channel is not part of this candidate review row.")),
        )?,
        Changed::Applied => mapped_toast(&name)?,
    }
    Ok(Redirect::back())
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct ChannelSearch {
    search: Option<String>,
}

/// The Manual Override's search (`getSearchResultsUsing()`): the user's channels of the map's
/// EPG whose name, display name or channel id holds the search, 50 at most.
pub async fn epg_channels(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<ChannelSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let map = find(&user, id).await?;
    let search = query.search.unwrap_or_default().to_lowercase();
    let channels = EpgChannel::query()
        .filter(
            EpgChannel::user_id.eq(user.id)
                & EpgChannel::epg_id.eq(map.epg_id)
                & db::any([
                    col("name").contains(&search),
                    col("display_name").contains(&search),
                    col("channel_id").contains(&search),
                ]),
        )
        .limit(50)
        .get()
        .await?;
    let epg_name = crate::models::Epg::query()
        .filter(crate::models::Epg::id.eq(map.epg_id))
        .value(crate::models::Epg::name)
        .await?
        .unwrap_or_else(|| "Unknown".to_owned());
    Ok(Json(
        channels
            .into_iter()
            .map(|channel| Choice::new(&channel.id.to_string(), &format!("{} [{epg_name}]", channel.name)))
            .collect(),
    ))
}

/// A mapped channel's "Unmap".
pub async fn unmap(user: Authenticated<User>, Params((id, channel)): Params<(i64, i64)>) -> laravel::Result<Redirect> {
    let map = reviewed(&user, id).await?;
    unmap_channels(&map, &[channel]).await
}

/// "Unmap selected".
pub async fn unmap_selected(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let map = reviewed(&user, id).await?;
    unmap_channels(&map, &ids(&input.keys)).await
}

/// `unmapMany()`: the map's mapped channels among `ids` cleared (`UnmapChannelEpg`).
async fn unmap_channels(map: &EpgMap, ids: &[i64]) -> laravel::Result<Redirect> {
    let ids: Vec<i64> = mapped_channels(map)
        .filter(Channel::id.is_in(ids.iter().copied()))
        .pluck(Channel::id)
        .await?;
    if ids.is_empty() {
        return Ok(Redirect::back());
    }
    let now = fresh_timestamp().await?;
    for chunk in ids.chunks(500) {
        Channel::query()
            .filter(Channel::id.is_in(chunk.iter().copied()))
            .update_values(
                db::Values::new()
                    .set("epg_channel_id", None::<i64>)
                    .set("updated_at", now),
            )
            .await?;
        epg_output::clear_cache_for_channel_ids(chunk).await?;
    }
    let message = lang::choice(
        ":count mapping cleared.|:count mappings cleared.",
        ids.len() as i64,
        &[("count", &ids.len())],
    );
    toast("success", &message, None)?;
    Ok(Redirect::back())
}
