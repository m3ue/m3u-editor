//! EPG Maps (`App\Filament\Resources\EpgMaps\EpgMapResource`): the user's EPG channel mapping
//! runs and their progress, with Map EPG to Playlist, Undo EPG Map, the edit form, Run Now,
//! Restart Now and delete.

pub(super) mod view;

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::col;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel_rust_wayfinder::Page;
use serde_json::{Map, Value, json};

use crate::epg::map_actions::{self, NewMap};
use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp, since, status_label, sync_time};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, RegexTester, Row, Table, TableQuery, Tone, Variant, toast,
};
use crate::models::{Epg, EpgMap, Group, Playlist, User};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, lang, strings};

const SEARCHABLE: &[&str] = &["name"];

const SORTABLE: &[&str] = &[
    "name",
    "status",
    "progress",
    "total_channel_count",
    "current_mapped_count",
    "channel_count",
    "mapped_count",
    "override",
    "recurring",
    "sync_time",
    "mapped_at",
];

const PREFIX_SUGGESTIONS: [&str; 7] = [
    "US: ",
    "UK: ",
    "CA: ",
    "^(US|UK|CA): ",
    "\\s*(FHD|HD)\\s*",
    "\\s+(FHD|HD).*$",
    "\\[.*\\]",
];

const QUALITY_SUGGESTIONS: [&str; 15] = [
    "hd", "fhd", "uhd", "4k", "8k", "sd", "720p", "1080p", "1080i", "2160p", "hdraw", "sdraw", "hevc", "h264", "h265",
];

/// The EPG maps.
#[derive(Page)]
#[page("epg-maps/Index")]
pub struct Index {
    table: Table,
}

/// The user's maps (`ListEpgMaps::getTableQuery()`).
fn owned(user: &User) -> laravel::db::Builder<EpgMap> {
    EpgMap::query().filter(EpgMap::user_id.eq(user.id))
}

pub async fn index(
    user: Authenticated<User>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let records = owned(&user).order_by(col("created_at").desc());
    let (maps, sort, pagination) = resource::paginate(records, &query, SEARCHABLE, SORTABLE, "id").await?;

    // `Review Candidates` needs the map's EPG to be the user's too
    let epg_ids: Vec<i64> = maps.iter().map(|map| map.epg_id).collect();
    let own_epgs: Vec<i64> = Epg::query()
        .filter(Epg::id.is_in(epg_ids) & Epg::user_id.eq(user.id))
        .pluck(Epg::id)
        .await?;
    let now = Timestamp::now();
    let timezone = app_time::timezone(Some(&GeneralSettings::load().await?.timezone_name()));
    let mut processing = false;
    let rows = maps
        .iter()
        .map(|map| {
            let running = matches!(map.status.as_str(), "processing" | "pending");
            processing |= running;
            let mut offered = vec!["delete", "edit", if running { "restart" } else { "run" }];
            if map.playlist_id.is_some() && own_epgs.contains(&map.epg_id) {
                offered.push("review");
            }
            let mut row = Row::new(map.id.to_string())
                .cell("name", map.name.clone())
                .cell("status", status_label(&map.status))
                .cell("progress", map.progress)
                .cell(
                    "group_ids",
                    match group_ids(map) {
                        Some(ids) => ids.len().to_string(),
                        None => lang::get("All"),
                    },
                )
                .cell("total_channel_count", map.total_channel_count)
                .cell("current_mapped_count", map.current_mapped_count)
                .cell("channel_count", map.channel_count)
                .cell("mapped_count", map.mapped_count)
                .cell("override", map.r#override)
                .cell("recurring", map.recurring)
                .cell("sync_time", sync_time(map.sync_time.unwrap_or(0.0)))
                .cell("mapped_at", map.mapped_at.map(|at| since(at, now, &timezone)))
                .actions(&offered);
            for (name, value) in form_values(map) {
                row = row.value(&name, value);
            }
            if map.playlist_id.is_none() {
                row = row.disable("override").disable("recurring");
            }
            row
        })
        .collect();

    let epgs = epg_choices(&user).await?;
    let playlists = playlist_choices(&user).await?;
    let trigram = trigram_available().await?;
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: columns(),
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: header_actions(&epgs, &playlists, trigram)
            .into_iter()
            .map(|action| {
                // This page's create action: the header draws it as its plus
                if action.name == "map" {
                    Action { name: "create".to_owned(), ..action }.icon(Icon::Plus)
                } else {
                    action
                }
            })
            .collect(),
        row_actions: vec![
            Action::delete("delete", "Delete", "/epg-maps/{key}")
                .icon_only()
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
            settings_fields(
                Action::put("edit", "Edit", "/epg-maps/{key}")
                    .icon(Icon::Pencil)
                    .icon_only()
                    .confirm("Edit EPG Map", None, "Save changes")
                    // Shown so the groups follow the map's playlist; it isn't saved
                    .field(Field::select("playlist_id", "Playlist", playlists).disabled(true)),
                trigram,
            ),
            Action::post("run", "Run Now", "/epg-maps/{key}/run")
                .icon(Icon::Play)
                .icon_only()
                .confirm(
                    "Run Now",
                    Some(
                        "Are you sure you want to manually trigger this EPG mapping to run again? This will not modify the \"Recurring\" setting.",
                    ),
                    "Run Now",
                ),
            Action::post("restart", "Restart Now", "/epg-maps/{key}/restart")
                .icon(Icon::RefreshCw)
                .icon_only()
                .confirm(
                    "Restart Now",
                    Some("Manually restart this EPG mapping? This will restart the existing mapping process."),
                    "Restart Now",
                ),
            Action::visit("review", "Review Candidates", "/epg-maps/{key}")
                .icon(Icon::Search)
                .icon_only(),
        ],
        bulk_actions: vec![
            Action::post("run", "Run Now", "/epg-maps/run")
                .icon(Icon::Play)
                .confirm(
                    "Run Now",
                    Some(
                        "Are you sure you want to manually trigger this EPG mapping to run again? This will not modify the \"Recurring\" setting.",
                    ),
                    "Run Now",
                ),
            Action::delete("delete", "Delete selected", "/epg-maps").confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        record_action: None,
        // `RefreshesOnSyncActivity`: quicker while one maps
        poll: Some(if processing { 3 } else { 10 }),
        select_all: None,
        filters: Vec::new(),
        empty: "No EPG maps".to_owned(),
    };
    Ok(Index { table }.render())
}

fn columns() -> Vec<Column> {
    vec![
        Column::text("name", "Name").sortable(),
        Column::badge("status", "Status").sortable().toggleable().colors(&[
            ("Pending", Tone::Gray),
            ("Processing", Tone::Warning),
            ("Completed", Tone::Success),
            ("Failed", Tone::Danger),
        ]),
        Column::progress("progress", "Progress")
            .sortable()
            .toggleable()
            .tooltip("Processing progress of the current or most recent mapping run. This is not the share of channels that were mapped."),
        Column::text("group_ids", "Groups")
            .toggleable()
            .tooltip("Number of playlist groups this mapping is limited to. \"All\" means every group in the playlist is included."),
        Column::text("total_channel_count", "Total Channels")
            .sortable()
            .toggleable()
            .tooltip("Live channels in scope for this mapping (selected groups, or the whole playlist) that have EPG mapping enabled. VOD channels and channels with EPG mapping turned off are not counted. Counted when the latest run started."),
        Column::text("current_mapped_count", "Currently Mapped")
            .sortable()
            .toggleable()
            .tooltip("Channels in scope that already had an EPG entry (manual or from earlier runs) when the latest run started."),
        Column::text("channel_count", "Search & Map")
            .sortable()
            .toggleable()
            .tooltip("Channels the latest run searched for a matching EPG entry. With \"Override\" on, this includes channels that were already mapped. With \"Override\" off, only unmapped channels are searched."),
        Column::text("mapped_count", "Newly Mapped")
            .sortable()
            .toggleable()
            .tooltip("Channels the latest run successfully matched to an EPG entry. This is not the total mapped count. With \"Override\" off, 0 is normal on later runs once everything is mapped."),
        Column::toggle("override", "Override", "/epg-maps/{key}/flags")
            .sortable()
            .toggleable()
            .tooltip("When on, channels that are already mapped are searched again and their EPG entry can be replaced. When off, existing mappings are kept and only unmapped channels are searched."),
        Column::toggle("recurring", "Recurring", "/epg-maps/{key}/flags")
            .sortable()
            .toggleable()
            .tooltip("When on, this mapping runs again automatically every time the EPG syncs."),
        Column::text("sync_time", "Sync Time")
            .sortable()
            .toggleable()
            .tooltip("How long the latest mapping run took to complete."),
        Column::text("mapped_at", "Last ran")
            .sortable()
            .toggleable()
            .tooltip("When the latest mapping run started."),
    ]
}

/// A map's groups, when it's limited to some.
fn group_ids(map: &EpgMap) -> Option<Vec<i64>> {
    crate::epg::mapping::map_ids(&map.group_ids).filter(|ids| !ids.is_empty())
}

/// The list's "Map EPG to Playlist" and "Undo EPG Map" (`ListEpgMaps::getHeaderActions()`),
/// which the Channels list offers too.
fn header_actions(epgs: &[(String, String)], playlists: &[(String, String)], trigram: bool) -> Vec<Action> {
    let epgs = epgs.to_vec();
    let playlists = playlists.to_vec();
    vec![
        settings_fields(
            Action::post("map", "Map EPG to Playlist", "/epg-maps")
                .icon(Icon::Link)
                .variant(Variant::Default)
                .confirm(
                    "Map EPG to Playlist",
                    Some("Map the selected EPG to the selected Playlist channels."),
                    "Map now",
                )
                .field(
                    Field::select("epg_id", "EPG", epgs)
                        .required()
                        .help("Select the EPG you would like to map from."),
                )
                .field(
                    Field::select("playlist_id", "Playlist", playlists.clone())
                        .required()
                        .sets_on_change(None, &[("group_ids", json!([]))])
                        .help("Select the playlist you would like to map to."),
                ),
            trigram,
        ),
        Action::post("unmap", "Undo EPG Map", "/epg-maps/unmap")
            .icon(Icon::Undo2)
            .confirm(
                "Undo EPG Map",
                Some("Clear EPG mappings for all channels of the selected playlist."),
                "Reset now",
            )
            .field(
                Field::select("playlist_id", "Playlist", playlists.clone())
                    .required()
                    .help("Playlist to clear EPG mappings for."),
            ),
    ]
}

/// "Map EPG to selected", a channel table's bulk action (`getForm(showPlaylist: false)`), posting
/// to `url`.
pub(crate) async fn map_selected_action(user: &User, url: impl Into<String>) -> laravel::Result<Action> {
    Ok(settings_fields_for(
        Action::post("map", "Map EPG to selected", url)
            .icon(Icon::Link)
            .confirm(
                "Map EPG to selected",
                Some("Map the selected EPG to the selected channel(s)."),
                "Map now",
            )
            .field(
                Field::select("epg_id", "EPG", epg_choices(user).await?)
                    .required()
                    .help("Select the EPG you would like to map from."),
            ),
        trigram_available().await?,
    ))
}

/// "Map EPG to selected" (`MapChannelsToEpg` with `ids`): a map of the user's selected channels
/// (`ids`, already scoped to them), queued.
pub(crate) async fn map_selected(user: &User, ids: Vec<i64>, input: &MapSettings) -> laravel::Result<()> {
    let Some(epg_id) = input.epg_id else {
        laravel::validation::invalid!(epg_id => lang::trans(
            "The :attribute field is required.",
            &[("attribute", &lang::trans("EPG", &[]))],
        ));
    };
    let epg = Epg::query()
        .filter(Epg::id.eq(epg_id) & Epg::user_id.eq(user.id))
        .first()
        .await?
        .or_abort(404)?;
    let new = NewMap {
        user_id: epg.user_id,
        epg_id: epg.id,
        playlist_id: None,
        channels: Some(ids),
        group_ids: None,
        r#override: input.r#override,
        recurring: false,
        settings: input.settings(None).await?,
    };
    let name = format!("{} custom channel mapping", epg.name);
    let uuid = strings::ordered_uuid(app_time::instant());
    map_actions::map(new, &name, &uuid, fresh_timestamp().await?).await?;
    toast(
        "success",
        "EPG to Channel mapping",
        Some(&lang::get(
            "Mapping started, you will be notified when the process is complete.",
        )),
    )?;
    Ok(())
}

/// The user's "Map EPG to Playlist" and "Undo EPG Map", for another page.
pub(crate) async fn map_actions(user: &User) -> laravel::Result<Vec<Action>> {
    Ok(header_actions(
        &epg_choices(user).await?,
        &playlist_choices(user).await?,
        trigram_available().await?,
    ))
}

/// `getForm()`'s fields after the EPG and playlist: the groups, the run's switches and the
/// matching settings (`settings.*`).
fn settings_fields(action: Action, trigram: bool) -> Action {
    settings_fields_for(
        action.field(
            Field::multi_select("group_ids", "Groups", Vec::new())
                .options_from("/epg-maps/groups", &["playlist_id"])
                .hidden_when_all(&[("playlist_id", json!(""))])
                .help("Optionally scope this mapping to specific group(s) instead of the entire playlist. Leave empty to include all groups."),
        ),
        trigram,
    )
}

/// The switches and matching settings, without the groups (`getForm(showPlaylist: false)`).
fn settings_fields_for(action: Action, trigram: bool) -> Action {
    action
        .field(Field::toggle("override", "Overwrite").help("Overwrite channels with existing mappings?"))
        .field(Field::toggle("recurring", "Recurring").help("Re-run this mapping everytime the EPG is synced?"))
        .field(
            Field::toggle("use_regex", "Use regex for filtering")
                .help("When enabled, channel attributes will be cleaned based on regex pattern instead of prefix before matching."),
        )
        .field(
            Field::tags("exclude_prefixes", "Channel prefixes to remove before matching", &PREFIX_SUGGESTIONS)
                .label_when("use_regex", true, "Regex patterns to remove before matching")
                .help("Press [tab] or [return] to add item. Leave empty to disable.")
                .regex_tester(RegexTester::new("u", "epg_channels").visible_when_equals("use_regex", true)),
        )
        .field(
            Field::toggle("advanced", "Show advanced settings")
                .help("Matching options most setups can leave at their defaults."),
        )
        .field(
            Field::toggle("skip_missing", "Skip channels without EPG ID")
                .visible_when("advanced")
                .help("When enabled, channels that do not have \"epg_channel_id\" or \"tvg-id\" will be skipped during the mapping process. Disable this to attempt to match all channels, even those without an EPG ID."),
        )
        .field(
            Field::toggle("prioritize_name_match", "Prioritize name/display name matching")
                .visible_when("advanced")
                .help("When enabled, exact matches on channel name/display name will be prioritized over channel_id matches. Enable this if your EPG has duplicate channel_ids for different quality versions (e.g., BBCOHD for \"BBC One HD\", \"BBC One HD²\", etc.). Disable if your EPG uses unique channel_ids."),
        )
        .field(
            Field::toggle("set_epg_icon", "Set preferred icon to EPG")
                .visible_when("advanced")
                .help("When enabled, matched channels will have their preferred icon set to \"EPG\" instead of \"Channel\". This uses the EPG channel icon as the preferred logo source."),
        )
        .field(
            Field::toggle("remove_quality_indicators", "Remove quality indicators")
                .visible_when("advanced")
                .help("When enabled, quality indicators (HD, FHD, UHD, 4K, 720p, 1080p, etc.) will be removed during fuzzy matching. Disable this if channels have similar names but different quality levels (e.g., \"Sport HD\" vs \"Sport FHD\")."),
        )
        .field(
            Field::tags("quality_indicators", "Custom quality indicators", &QUALITY_SUGGESTIONS)
                .placeholder("e.g. raw, hevc, h265")
                .visible_when("advanced")
                .visible_when("remove_quality_indicators")
                .help("Override the default quality indicator list. Press [tab] or [return] to add. Leave empty to use the built-in defaults (hd, fhd, uhd, 4k, 8k, sd, 720p, 1080p, etc.)."),
        )
        .field(trigram_field(trigram).visible_when("advanced"))
        .field(
            Field::number("similarity_threshold", "Minimum Similarity (%)", Some(0), Some(100))
                .default("70")
                .suffix("%")
                .visible_when("advanced")
                .help("Minimum similarity percentage required for a match (0-100). Higher = stricter matching. Default: 70%"),
        )
        .field(
            Field::number("fuzzy_max_distance", "Maximum Fuzzy Distance", Some(0), Some(100))
                .default("25")
                .visible_when("advanced")
                .help("Maximum Levenshtein distance allowed for fuzzy matching. Lower = stricter matching. Default: 25"),
        )
        .field(
            Field::number("exact_match_distance", "Exact Match Distance", Some(0), Some(50))
                .default("8")
                .visible_when("advanced")
                .help("Maximum distance for exact matches. Lower = stricter exact matching. Default: 8"),
        )
}

/// "Widen matching with pg_trgm similarity", which needs the extension.
fn trigram_field(available: bool) -> Field {
    let field = Field::toggle(
        "trigram_matching_enabled",
        "Widen matching with pg_trgm similarity (Postgres only)",
    );
    if available {
        field
            .info("Runs an extra similarity check against every candidate (e.g. matches \"Soprtsnet\" to \"Sportsnet\"). Only enable this if you're missing matches due to spelling variations.")
            .help("Catches typos and misspellings, but slows down mapping. Off by default.")
    } else {
        field
            .disabled(true)
            .info("Run \"m3ue configure-pg-trgm\" on an external Postgres database to enable this. The embedded database sets this up automatically.")
            .help("Requires the pg_trgm extension on your Postgres database.")
    }
}

/// `SimilaritySearchService::trigramMatchingAvailable()`.
async fn trigram_available() -> laravel::Result<bool> {
    laravel::db::table("pg_extension")
        .filter(col("extname").eq("pg_trgm"))
        .exists()
        .await
}

/// The edit form's values: the map's playlist, groups, switches and settings.
fn form_values(map: &EpgMap) -> Vec<(String, Value)> {
    let settings = map.settings.clone().unwrap_or_else(|| json!({}));
    let mut values = vec![
        (
            "playlist_id".to_owned(),
            json!(map.playlist_id.map(|id| id.to_string()).unwrap_or_default()),
        ),
        (
            "group_ids".to_owned(),
            json!(
                group_ids(map)
                    .unwrap_or_default()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            ),
        ),
        ("override".to_owned(), json!(map.r#override)),
        ("recurring".to_owned(), json!(map.recurring)),
        ("advanced".to_owned(), json!(advanced_customized(&settings))),
    ];
    for name in [
        "use_regex",
        "skip_missing",
        "prioritize_name_match",
        "set_epg_icon",
        "remove_quality_indicators",
        "trigram_matching_enabled",
    ] {
        values.push((name.to_owned(), json!(truthy(settings.get(name)))));
    }
    for name in ["exclude_prefixes", "quality_indicators"] {
        let list: Vec<String> = settings
            .get(name)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        values.push((name.to_owned(), json!(list)));
    }
    for name in ["similarity_threshold", "fuzzy_max_distance", "exact_match_distance"] {
        if let Some(value) = settings.get(name).filter(|value| !value.is_null()) {
            let text = match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            values.push((name.to_owned(), json!(text)));
        }
    }
    values
}

/// The advanced settings with what a new map saves while they're hidden (the form's defaults;
/// the custom quality indicators are only saved while their switch is on).
fn advanced_defaults() -> [(&'static str, Option<Value>); 9] {
    [
        ("skip_missing", Some(json!(false))),
        ("prioritize_name_match", Some(json!(false))),
        ("set_epg_icon", Some(json!(false))),
        ("remove_quality_indicators", Some(json!(false))),
        ("quality_indicators", None),
        ("trigram_matching_enabled", Some(json!(false))),
        ("similarity_threshold", Some(json!(70))),
        ("fuzzy_max_distance", Some(json!(25))),
        ("exact_match_distance", Some(json!(8))),
    ]
}

/// Whether a map's advanced settings differ from the defaults, so its edit form starts with them
/// shown.
fn advanced_customized(settings: &Value) -> bool {
    advanced_defaults().iter().any(|(name, default)| {
        let Some(value) = settings.get(*name).filter(|value| !value.is_null()) else {
            return false;
        };
        match (default, value) {
            (Some(default), Value::String(text)) => {
                text.trim().parse::<i64>().map(Value::from).ok().as_ref() != Some(default)
            }
            (Some(default), value) => value != default,
            (None, Value::Array(items)) => !items.is_empty(),
            (None, _) => false,
        }
    })
}

/// PHP's truthiness of a stored setting.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::String(text)) => !strings::falsy(text),
        _ => false,
    }
}

/// The user's EPGs, the standard ones first, then the merged ones, each by name.
async fn epg_choices(user: &User) -> laravel::Result<Vec<(String, String)>> {
    let epgs = Epg::query()
        .filter(Epg::user_id.eq(user.id))
        .order_by(Epg::name.asc())
        .get()
        .await?;
    let (merged, standard): (Vec<_>, Vec<_>) = epgs.into_iter().partition(|epg| epg.is_merged == Some(true));
    Ok(standard
        .into_iter()
        .chain(merged)
        .map(|epg| (epg.id.to_string(), epg.name))
        .collect())
}

async fn playlist_choices(user: &User) -> laravel::Result<Vec<(String, String)>> {
    Ok(Playlist::query()
        .filter(Playlist::user_id.eq(user.id))
        .order_by(Playlist::name.asc())
        .get()
        .await?
        .into_iter()
        .map(|playlist| (playlist.id.to_string(), playlist.name))
        .collect())
}

#[laravel::query]
pub struct GroupQuery {
    playlist_id: Option<i64>,
}

/// The groups field's options: the playlist's live groups that have a name.
pub async fn groups(user: Authenticated<User>, Query(query): Query<GroupQuery>) -> laravel::Result<Json<Vec<Choice>>> {
    let Some(playlist_id) = query.playlist_id else {
        return Ok(Json(Vec::new()));
    };
    let choices = Group::query()
        .filter(
            Group::user_id.eq(user.id)
                & Group::playlist_id.eq(playlist_id)
                & col("type").eq("live")
                & Group::name.is_not_null(),
        )
        .order_by(Group::name.asc())
        .get()
        .await?
        .into_iter()
        .map(|group| Choice::new(&group.id.to_string(), group.name.as_deref().unwrap_or_default()))
        .collect();
    Ok(Json(choices))
}

/// The form's settings and switches.
#[laravel::input]
#[validate(anyone)]
pub struct MapSettings {
    /// A bulk "Map EPG to selected"'s channels.
    #[serde(default)]
    pub(crate) keys: Vec<String>,
    /// Select all's channels instead (`list::Selection`).
    pub(crate) selection: Option<crate::http::handlers::ui::resource::list::Selection>,
    /// Map EPG to Playlist's (the edit form shows the map's playlist, but doesn't save it).
    epg_id: Option<i64>,
    playlist_id: Option<i64>,
    #[serde(default)]
    group_ids: Vec<String>,
    #[serde(default)]
    r#override: bool,
    #[serde(default)]
    recurring: bool,
    /// "Show advanced settings": off, the advanced settings aren't sent, and keep `stored`.
    #[serde(default)]
    advanced: bool,
    #[serde(default)]
    use_regex: bool,
    #[serde(default)]
    exclude_prefixes: Vec<String>,
    #[serde(default)]
    skip_missing: bool,
    #[serde(default)]
    prioritize_name_match: bool,
    #[serde(default)]
    set_epg_icon: bool,
    #[serde(default)]
    remove_quality_indicators: bool,
    #[serde(default)]
    quality_indicators: Vec<String>,
    trigram_matching_enabled: Option<bool>,
    #[validate(min_value(0), max_value(100), label = "Minimum Similarity (%)")]
    similarity_threshold: Option<i64>,
    #[validate(min_value(0), max_value(100), label = "Maximum Fuzzy Distance")]
    fuzzy_max_distance: Option<i64>,
    #[validate(min_value(0), max_value(50), label = "Exact Match Distance")]
    exact_match_distance: Option<i64>,
}

impl MapSettings {
    /// The groups, or none for the whole playlist.
    fn group_ids(&self) -> Option<Vec<i64>> {
        let ids: Vec<i64> = self.group_ids.iter().filter_map(|id| id.parse().ok()).collect();
        (!ids.is_empty()).then_some(ids)
    }

    /// The `settings` the form saves (Filament's dehydrated `settings.*` fields: a hidden or
    /// disabled one is left out). With the advanced settings hidden, those keep the map's
    /// `stored` values, else the defaults.
    async fn settings(&self, stored: Option<&Value>) -> laravel::Result<Value> {
        let mut settings = Map::new();
        settings.insert("use_regex".into(), json!(self.use_regex));
        settings.insert("exclude_prefixes".into(), json!(self.exclude_prefixes));
        if !self.advanced {
            let stored = stored.and_then(Value::as_object);
            for (name, default) in advanced_defaults() {
                let kept = stored.and_then(|stored| stored.get(name)).cloned();
                if let Some(value) = kept.or(default) {
                    settings.insert(name.into(), value);
                }
            }
            if !trigram_available().await? {
                settings.remove("trigram_matching_enabled");
            }
            return Ok(Value::Object(settings));
        }
        settings.insert("skip_missing".into(), json!(self.skip_missing));
        settings.insert("prioritize_name_match".into(), json!(self.prioritize_name_match));
        settings.insert("set_epg_icon".into(), json!(self.set_epg_icon));
        settings.insert(
            "remove_quality_indicators".into(),
            json!(self.remove_quality_indicators),
        );
        if self.remove_quality_indicators {
            settings.insert("quality_indicators".into(), json!(self.quality_indicators));
        }
        if trigram_available().await? {
            settings.insert(
                "trigram_matching_enabled".into(),
                json!(self.trigram_matching_enabled.unwrap_or(false)),
            );
        }
        settings.insert("similarity_threshold".into(), json!(self.similarity_threshold));
        settings.insert("fuzzy_max_distance".into(), json!(self.fuzzy_max_distance));
        settings.insert("exact_match_distance".into(), json!(self.exact_match_distance));
        Ok(Value::Object(settings))
    }

    /// The picked groups that are the playlist's live groups.
    async fn owned_groups(&self, user: &User, playlist_id: Option<i64>) -> laravel::Result<Option<Vec<i64>>> {
        let (Some(ids), Some(playlist_id)) = (self.group_ids(), playlist_id) else {
            return Ok(None);
        };
        let owned: Vec<i64> = Group::query()
            .filter(Group::user_id.eq(user.id) & Group::playlist_id.eq(playlist_id) & Group::id.is_in(ids.clone()))
            .pluck(Group::id)
            .await?;
        let kept: Vec<i64> = ids.into_iter().filter(|id| owned.contains(id)).collect();
        Ok((!kept.is_empty()).then_some(kept))
    }
}

/// "Map EPG to Playlist" (`MapChannelsToEpg`): the map, queued to run.
pub async fn store(user: Authenticated<User>, Valid(input): Valid<MapSettings>) -> laravel::Result<Redirect> {
    let required = |label: &str| {
        lang::trans(
            "The :attribute field is required.",
            &[("attribute", &lang::trans(label, &[]))],
        )
    };
    let Some(epg_id) = input.epg_id else {
        laravel::validation::invalid!(epg_id => required("EPG"));
    };
    let Some(playlist_id) = input.playlist_id else {
        laravel::validation::invalid!(playlist_id => required("Playlist"));
    };
    let epg = Epg::query()
        .filter(Epg::id.eq(epg_id) & Epg::user_id.eq(user.id))
        .first()
        .await?
        .or_abort(404)?;
    let playlist = Playlist::query()
        .filter(Playlist::id.eq(playlist_id) & Playlist::user_id.eq(user.id))
        .first()
        .await?
        .or_abort(404)?;
    let new = NewMap {
        user_id: epg.user_id,
        epg_id: epg.id,
        playlist_id: Some(playlist.id),
        channels: None,
        group_ids: input.owned_groups(&user, Some(playlist.id)).await?,
        r#override: input.r#override,
        recurring: input.recurring,
        settings: input.settings(None).await?,
    };
    let name = format!("{} -> {} mapping", epg.name, playlist.name);
    let uuid = strings::ordered_uuid(app_time::instant());
    map_actions::map(new, &name, &uuid, fresh_timestamp().await?).await?;
    toast(
        "success",
        "EPG to Channel mapping",
        Some(&lang::get(
            "Channel mapping started, you will be notified when the process is complete.",
        )),
    )?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct UnmapForm {
    #[validate(required, label = "Playlist")]
    playlist_id: Option<i64>,
}

/// "Undo EPG Map" (`UnmapPlaylistEpg`).
pub async fn unmap(user: Authenticated<User>, Valid(input): Valid<UnmapForm>) -> laravel::Result<Redirect> {
    let playlist = Playlist::query()
        .filter(Playlist::id.eq(input.playlist_id.unwrap_or_default()) & Playlist::user_id.eq(user.id))
        .first()
        .await?
        .or_abort(404)?;
    map_actions::unmap_playlist(playlist.id, fresh_timestamp().await?).await?;
    toast(
        "success",
        "EPG Channel mapping removed",
        Some(&lang::get("Channel mapping removed for the selected Playlist.")),
    )?;
    Ok(Redirect::back())
}

/// "Edit": the groups, switches and settings (`$record->update($data)`).
pub async fn update(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<MapSettings>,
) -> laravel::Result<Redirect> {
    let map = find(&user, id).await?;
    let groups = input.owned_groups(&user, map.playlist_id).await?;
    let settings = input.settings(map.settings.as_ref()).await?;
    let changes = BTreeMap::from([
        ("group_ids", (map.group_ids.clone(), groups.map(|ids| json!(ids)))),
        ("settings", (map.settings.clone(), Some(settings))),
    ]);
    let mut values = laravel::db::Values::new();
    let mut dirty = false;
    for (column, (before, after)) in changes {
        if before != after {
            values = values.set(column, after);
            dirty = true;
        }
    }
    // A custom channel mapping has neither switch (`->disabled()` isn't saved)
    if map.playlist_id.is_some() {
        if map.r#override != input.r#override {
            values = values.set("override", input.r#override);
            dirty = true;
        }
        if map.recurring != input.recurring {
            values = values.set("recurring", input.recurring);
            dirty = true;
        }
    }
    if dirty {
        EpgMap::query()
            .filter(EpgMap::id.eq(map.id))
            .update_values(values.set("updated_at", fresh_timestamp().await?))
            .await?;
    }
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    r#override: Option<bool>,
    recurring: Option<bool>,
}

/// The Override and Recurring switches, which a custom channel mapping doesn't have.
pub async fn flags(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let map = find(&user, id).await?;
    laravel::abort_if(map.playlist_id.is_none(), 403)?;
    let mut values = laravel::db::Values::new();
    let mut dirty = false;
    if let Some(value) = input.r#override.filter(|value| *value != map.r#override) {
        values = values.set("override", value);
        dirty = true;
    }
    if let Some(value) = input.recurring.filter(|value| *value != map.recurring) {
        values = values.set("recurring", value);
        dirty = true;
    }
    if dirty {
        EpgMap::query()
            .filter(EpgMap::id.eq(map.id))
            .update_values(values.set("updated_at", fresh_timestamp().await?))
            .await?;
    }
    Ok(Redirect::back())
}

async fn find(user: &User, id: i64) -> laravel::Result<EpgMap> {
    owned(user).filter(EpgMap::id.eq(id)).first().await?.or_abort(404)
}

async fn selected(user: &User, keys: &[String]) -> laravel::Result<Vec<EpgMap>> {
    let ids: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    owned(user).filter(EpgMap::id.is_in(ids)).get().await
}

/// "Run Now".
pub async fn run(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let map = find(&user, id).await?;
    map_actions::run(&map, false, fresh_timestamp().await?).await?;
    toast(
        "success",
        "EPG mapping started",
        Some(&lang::get("The EPG mapping process has been initiated.")),
    )?;
    Ok(Redirect::back())
}

/// "Restart Now".
pub async fn restart(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let map = find(&user, id).await?;
    map_actions::run(&map, true, fresh_timestamp().await?).await?;
    toast(
        "success",
        "EPG mapping restarted",
        Some(&lang::get("The EPG mapping process has been re-initiated.")),
    )?;
    Ok(Redirect::back())
}

/// "Run Now" for the selected maps.
pub async fn run_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let now = fresh_timestamp().await?;
    for map in selected(&user, &input.keys).await? {
        map_actions::run(&map, false, now).await?;
    }
    toast(
        "success",
        "EPG mapping started",
        Some(&lang::get(
            "The EPG mapping process has been initiated for the selected mappings.",
        )),
    )?;
    Ok(Redirect::back())
}

/// "Delete".
pub async fn destroy(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let map = find(&user, id).await?;
    map_actions::delete(&map).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// "Delete selected".
pub async fn destroy_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    for map in selected(&user, &input.keys).await? {
        map_actions::delete(&map).await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
