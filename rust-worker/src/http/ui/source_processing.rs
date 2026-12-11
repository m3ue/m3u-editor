//! The source form's Processing tab (`PlaylistResource::getForm()`'s `$processingFields`):
//! what an import takes (its groups, prefixes and file types), stream probing, what new
//! content starts enabled, the series, VOD and media server options, Auto-Merge, the rules (URL
//! find & replace on import; find & replace, enable/disable and sorting after each sync) and
//! Auto-Add to Custom Playlist. The
//! import preferences are flat fields here, merged back into `import_prefs` on save.

use std::collections::{BTreeMap, BTreeSet};

use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::validation::{Field as InputField, InputValue, Message, RuleError, ValidationRule};
use serde_json::{Value, json};

use super::resource::{
    Choice, Field, FormSection, FormTab, Icon, Picked, RegexTester, TableSelectColumn, TableSelectPage,
    TableSelectQuery, TableSelectRow,
};
use crate::models::{Category, Channel, Group, OutputCustomPlaylist, Playlist, SourceCategory, SourceGroup};
use crate::support::pcre::Pattern;
use crate::support::{json as php_json, lang};

/// `MEDIA_SERVER_SOURCES`: a media server's own source (`isMediaServerPlaylist()`).
const MEDIA_SERVER_SOURCES: [&str; 5] = ["emby", "jellyfin", "plex", "local_media", "aiostreams"];

/// `ProbeCircuitBreaker::MIN_SAMPLE`: the probes a run makes before it may pause.
const PROBE_MIN_SAMPLE: i64 = 20;

/// The prefix fields' suggestions.
const PREFIX_SUGGESTIONS: [&str; 6] = ["US -", "UK -", "CA -", "^(US|UK|CA)", "Sports.*HD$", r"\[.*\]"];

/// The import preferences the tab edits, each a flat field: its key and its value when unset.
pub(super) const IMPORT_PREF_TOGGLES: [(&str, bool); 7] = [
    ("import_via_category", false),
    ("preprocess", false),
    ("use_regex", false),
    // The importer treats a missing default option as on
    ("channel_default_mapping_enabled", true),
    ("channel_default_merge_enabled", true),
    ("channel_default_probe_enabled", true),
    ("vod_channel_default_merge_enabled", true),
];

/// The import preferences that are lists.
pub(super) const IMPORT_PREF_LISTS: [&str; 7] = [
    "selected_groups",
    "included_group_prefixes",
    "selected_vod_groups",
    "included_vod_group_prefixes",
    "selected_categories",
    "included_category_prefixes",
    "ignored_file_types",
];

/// The tab.
pub(super) async fn tab(playlist: &Playlist) -> laravel::Result<FormTab> {
    let xtream_only = |field: Field| field.visible_when_equals("xtream", "1");
    let prefixes = |name: &str, label: &str, samples: &str| {
        Field::tags(name, label, &PREFIX_SUGGESTIONS)
            .label_when("use_regex", true, "Regex patterns to import")
            .help("Press [tab] or [return] to add item.")
            .regex_tester(RegexTester::new("u", samples).visible_when_equals("use_regex", true))
    };

    let mut sections = vec![
        FormSection::new(
            Some("Playlist Processing"),
            vec![
                xtream_only(
                    Field::toggle("import_via_category", "Fetch by category")
                        .info("This may slow down the import process but can help with larger playlists that time out when fetching all items at once.")
                        .help("When enabled, the playlist will fetch items by category."),
                ),
                Field::toggle("preprocess", "Preprocess playlist").help(
                    "When enabled, the playlist will be preprocessed before importing. You can then select which groups you would like to import.",
                ),
                Field::toggle("use_regex", "Use regex for filtering")
                    .visible_when("preprocess")
                    .help("When enabled, groups will be included based on regex pattern match instead of prefix."),
            ],
        )
        .description("Processing settings for the playlist")
        .columns(2),
        FormSection::new(
            Some("Live channel processing"),
            vec![
                picker(
                    playlist,
                    "selected_groups",
                    "Live groups to import",
                    "source-groups/live",
                    &group_names(playlist.id, "live").await?,
                    ("Select live groups", "Search live groups"),
                )
                .clearable("Are you sure you want to clear all selected live groups?")
                .help("NOTE: If the list is empty, sync the playlist and check again once complete."),
                prefixes("included_group_prefixes", "Live group prefixes to import", "groups"),
            ],
        )
        .visible_when("preprocess")
        .columns(2),
        FormSection::new(
            Some("VOD processing"),
            vec![
                picker(
                    playlist,
                    "selected_vod_groups",
                    "VOD groups to import",
                    "source-groups/vod",
                    &group_names(playlist.id, "vod").await?,
                    ("Select VOD groups", "Search VOD groups"),
                )
                .clearable("Are you sure you want to clear all selected VOD groups?")
                .help("NOTE: If the list is empty, sync the playlist and check again once complete."),
                prefixes("included_vod_group_prefixes", "VOD group prefixes to import", "vod_groups"),
            ],
        )
        .visible_when("preprocess")
        .visible_when_equals("xtream", "1")
        .columns(2),
        FormSection::new(
            Some("Series processing"),
            vec![
                picker(
                    playlist,
                    "selected_categories",
                    "Categories to import",
                    "source-categories",
                    &category_names(playlist.id).await?,
                    ("Select categories", "Search categories"),
                )
                .clearable("Are you sure you want to clear all selected categories?")
                .help("NOTE: If the list is empty, sync the playlist and check again once complete."),
                prefixes("included_category_prefixes", "Category prefixes to import", "categories"),
            ],
        )
        .visible_when("preprocess")
        .visible_when_equals("xtream", "1")
        .columns(2),
        FormSection::new(
            None,
            vec![
                Field::tags("ignored_file_types", "Ignored file types", &[".avi", ".mkv", ".mp4"])
                    .help("Press [tab] or [return] to add item. You can ignore certain file types from being imported (.e.g.: \".mkv\", \".mp4\", etc.) This is useful for ignoring VOD or other unwanted content."),
            ],
        ),
        url_rules_section(),
        probing_section(),
        auto_enable_section(),
        FormSection::new(
            Some("Series Processing"),
            vec![
                Field::toggle("auto_fetch_series_metadata", "Fetch metadata")
                    .info("Recommend leaving this disabled unless you are including Series in the M3U output or syncing stream files. When accessing via the Xtream API, metadata will be automatically fetched.")
                    .help("Fetches episode metadata for enabled series after each sync. Required for stream file sync."),
                Field::toggle("auto_sync_series_stream_files", "Sync stream files")
                    .info(r#"Requires "Fetch metadata" to be enabled. Stream files will be generated after metadata has been fully fetched."#)
                    .help(r#"Generates .strm files for enabled series after metadata fetch completes. Requires "Fetch metadata" to be enabled."#),
                Field::toggle("include_series_in_m3u", "Include series in M3U output")
                    .info(r#"Enable this to output your enabled series in the M3U file. It is recommended to enable the "Fetch metadata" option when enabled, otherwise you will need to manually fetch metadata for each series."#)
                    .help(r#"When enabled, series will be included in the M3U output. It is recommended to enable the "Fetch metadata" option when enabled."#),
                Field::toggle("preserve_series_metadata", "Preserve local metadata")
                    .column_span_full()
                    .info(r#"New series, seasons and episodes still import normally, and removed ones are still cleaned up. Choosing "Overwrite Existing Metadata" on a metadata refresh replaces the stored values."#)
                    .help("Keeps stored details, artwork and episode data (manual edits or TMDB) on existing series during provider syncs. The provider only fills blank fields."),
            ],
        )
        .description("Processing options for playlist series")
        .visible_when_equals("xtream", "1")
        .columns(3),
        FormSection::new(
            Some("VOD Processing"),
            vec![
                Field::toggle("auto_fetch_vod_metadata", "Fetch metadata")
                    .info("Enable this to automatically fetch metadata for enabled VOD channels. When accessing via the Xtream API, metadata will be automatically fetched.")
                    .help("This will only fetch metadata for enabled VOD channels."),
                Field::toggle("auto_sync_vod_stream_files", "Sync stream files")
                    .info("Enable this to automatically sync stream files for enabled VOD channels.")
                    .help("This will only sync stream files for enabled VOD channels."),
                Field::toggle("include_vod_in_m3u", "Include VOD in M3U output")
                    .info("Enable this to output your enabled VOD channels in the M3U file.")
                    .help("When enabled, VOD channels will be included in the M3U output."),
                Field::toggle("preserve_vod_metadata", "Preserve local metadata")
                    .column_span_full()
                    .info("New movies still import normally, and removed ones are still cleaned up. Stream URLs keep updating so playback is unaffected.")
                    .help("Keeps stored details, rating, year and added date (manual edits or TMDB) on existing movies during provider syncs."),
            ],
        )
        .description("Processing options for playlist VOD")
        .visible_when_equals("xtream", "1")
        .columns(3),
    ];
    if !is_media_server(playlist) {
        sections.push(
            FormSection::new(
                Some("Media Server Sources"),
                vec![
                    Field::toggle("prefer_media_server_sources", "Prefer media server sources")
                        .info("When a VOD movie or series episode matches an item in your Emby, Jellyfin, Plex, or local media integrations (by TMDB/TVDB/IMDB ID), stream the integration's file instead of the provider's. Falls back to the provider if the media source is unavailable.")
                        .help("Requires TMDB IDs on this playlist (enable TMDB lookup or metadata fetch)."),
                ],
            )
            .description("Use matching files from your media server integrations instead of provider streams")
            .columns(3),
        );
    }

    // Beside the file types, as the panel nested it in Playlist Processing
    if super::source_dynamic_groups::enabled() {
        sections.insert(5, super::source_dynamic_groups::section(playlist).await?);
    }
    sections.extend(auto_merge_sections(playlist).await?);
    sections.extend(rules_sections(playlist).await?);
    sections.push(auto_add_section(playlist).await?);

    Ok(FormTab::new("processing", "Processing", sections).icon(Icon::RefreshCw))
}

/// Stream Probing: Live, then VOD and series, then what both share.
fn probing_section() -> FormSection {
    let either_probes = |field: Field| {
        field.hidden_when_all(&[
            ("auto_probe_streams", json!(false)),
            ("auto_probe_vod_streams", json!(false)),
        ])
    };
    FormSection::new(
        Some("Stream Probing"),
        vec![
            Field::toggle("auto_probe_streams", "Probe Live streams after sync")
                .column_span_full()
                .info(&format!(
                    "{} {}",
                    lang::trans("When enabled, live channels will be probed with ffprobe after sync to collect stream metadata (codec, resolution, bitrate) and store it to the database for fast retrieval.", &[]),
                    lang::trans("Required for fast channel switching when using the emby-xtream plugin.", &[]),
                )),
            Field::toggle("auto_probe_streams_only_unprobed", "Only probe Live streams that have not been probed before")
                .on()
                .visible_when("auto_probe_streams")
                .info("Keeps automatic Live stream probing incremental by skipping streams that already have stored stream metadata."),
            Field::toggle("auto_probe_streams_include_disabled", "Include disabled Live streams")
                .visible_when("auto_probe_streams")
                .info("Also probes disabled Live streams after sync while still respecting the per-channel probe opt-out setting."),
            Field::toggle("auto_probe_vod_streams", "Probe VOD & series streams after sync")
                .column_span_full()
                .info("When enabled, both VOD movies and series episodes are automatically probed after each sync. This significantly increases sync time but enables Trash Guide naming with stream-stat-based quality/codec/HDR detection. It falls back to existing TMDB metadata where probing is not possible."),
            Field::toggle(
                "auto_probe_vod_streams_only_unprobed",
                "Only probe VOD and series streams that have not been probed before",
            )
            .on()
            .visible_when("auto_probe_vod_streams")
            .info("Keeps automatic VOD and series probing incremental by skipping streams that already have stored stream metadata."),
            Field::toggle("auto_probe_vod_streams_include_disabled", "Include disabled VOD and series streams")
                .visible_when("auto_probe_vod_streams")
                .info("Also probes disabled VOD streams and series episodes after sync while still respecting the per-stream probe opt-out setting."),
            Field::number(
                "auto_probe_vod_streams_retry_failed_days",
                "Retry failed probes after (days)",
                Some(0),
                Some(365),
            )
            .required()
            .default("7")
            .visible_when("auto_probe_vod_streams")
            .visible_when("auto_probe_vod_streams_only_unprobed")
            .info("When only probing streams that have not been probed before, VOD streams and episodes whose probe failed are skipped until this many days have passed.")
            .help("Set to 0 to retry on every sync."),
            Field::number(
                "auto_probe_vod_streams_failure_threshold",
                "Pause probing when failures exceed (%)",
                Some(0),
                Some(100),
            )
            .required()
            .default("80")
            .visible_when("auto_probe_vod_streams")
            .info(&lang::trans(
                "Stops an automatic VOD and series probe run once at least :count streams have been probed and more than this share of them failed, which usually means the provider is unreachable.",
                &[("count", &PROBE_MIN_SAMPLE)],
            ))
            .help("Set to 0 to never pause."),
            Field::select(
                "auto_probe_series_scope",
                "Series episodes to probe",
                vec![
                    ("all".to_owned(), "All Episodes".to_owned()),
                    ("season".to_owned(), "First episode of each season".to_owned()),
                    ("series".to_owned(), "First episode of each series".to_owned()),
                ],
            )
            .required()
            .column_span_full()
            .visible_when("auto_probe_vod_streams")
            .info("Episodes of a season usually share codec, resolution, HDR and audio tracks. Probing only the first episode of each season or series and reusing its stream info for the others makes series probing much faster on large catalogs."),
            either_probes(
                Field::toggle("probe_use_batching", "Parallel processing")
                    .info("Process in parallel rather than one-at-a-time for significantly faster results."),
            ),
            either_probes(
                Field::number("probe_timeout", "Probe timeout (seconds)", Some(5), Some(60))
                    .required()
                    .default("15")
                    .info("Seconds to wait per stream (5 to 60). Streams that do not respond within this window will be skipped."),
            ),
        ],
    )
    .description("Configure automatic stream probing after each playlist sync.")
    .columns(2)
}

/// Auto-Enable Settings, with the default options for new Live and VOD channels.
fn auto_enable_section() -> FormSection {
    FormSection::new(
        Some("Auto-Enable Settings"),
        vec![
            Field::toggle("enable_channels", "Enable new Live channels")
                .column_span_full()
                .help("When enabled, newly added Live channels will be enabled by default."),
            Field::toggle("channel_default_mapping_enabled", "Enable EPG mapping by default")
                .on()
                .visible_when("enable_channels")
                .help("When enabled, newly added channels will have EPG mapping enabled by default on sync."),
            Field::toggle("channel_default_merge_enabled", "Enable merging by default")
                .on()
                .visible_when("enable_channels")
                .help("When enabled, newly added channels will have merging enabled by default on sync."),
            Field::toggle("channel_default_probe_enabled", "Enable stream probing by default")
                .on()
                .visible_when("enable_channels")
                .help("When enabled, newly added channels will be included in automatic stream probing after sync."),
            Field::toggle("enable_vod_channels", "Enable new VOD channels")
                .column_span_full()
                .visible_when_equals("xtream", "1")
                .help("When enabled, newly added VOD channels will be enabled by default."),
            Field::toggle("vod_channel_default_merge_enabled", "Enable merging by default")
                .on()
                .column_span_full()
                .visible_when_equals("xtream", "1")
                .visible_when("enable_vod_channels")
                .help("When enabled, newly added VOD channels will have merging enabled by default on sync."),
            Field::toggle("enable_series", "Enable new series")
                .column_span_full()
                .visible_when_equals("xtream", "1")
                .help("When enabled, newly added series will be enabled by default on sync."),
        ],
    )
    .description("Settings for automatically enabling new content")
    .columns(2)
}

/// Whether the source is a media server's own (`isMediaServerPlaylist()`).
fn is_media_server(playlist: &Playlist) -> bool {
    MEDIA_SERVER_SOURCES.contains(&playlist.source_type.as_deref().unwrap_or_default())
}

/// The tab's values: the import preferences (each unset one at its default) and the columns.
pub(super) fn values(playlist: &Playlist) -> Vec<(String, Value)> {
    let prefs = playlist.import_prefs.as_ref().filter(|prefs| prefs.is_object());
    let pref = |key: &str| prefs.and_then(|prefs| prefs.get(key)).filter(|value| !value.is_null());
    let mut values = Vec::new();
    for (key, default) in IMPORT_PREF_TOGGLES {
        values.push((key.to_owned(), json!(pref(key).map_or(default, php_json::truthy))));
    }
    for key in IMPORT_PREF_LISTS {
        let items: Vec<String> = crate::playlist::output::items(pref(key))
            .iter()
            .map(php_json::to_string)
            .collect();
        values.push((key.to_owned(), json!(items)));
    }
    let columns = [
        ("auto_probe_streams", json!(playlist.auto_probe_streams)),
        (
            "auto_probe_streams_only_unprobed",
            json!(playlist.auto_probe_streams_only_unprobed),
        ),
        (
            "auto_probe_streams_include_disabled",
            json!(playlist.auto_probe_streams_include_disabled),
        ),
        ("auto_probe_vod_streams", json!(playlist.auto_probe_vod_streams)),
        (
            "auto_probe_vod_streams_only_unprobed",
            json!(playlist.auto_probe_vod_streams_only_unprobed),
        ),
        (
            "auto_probe_vod_streams_include_disabled",
            json!(playlist.auto_probe_vod_streams_include_disabled),
        ),
        (
            "auto_probe_vod_streams_retry_failed_days",
            json!(playlist.auto_probe_vod_streams_retry_failed_days),
        ),
        (
            "auto_probe_vod_streams_failure_threshold",
            json!(playlist.auto_probe_vod_streams_failure_threshold),
        ),
        ("auto_probe_series_scope", json!(playlist.auto_probe_series_scope)),
        ("probe_use_batching", json!(playlist.probe_use_batching)),
        ("probe_timeout", json!(playlist.probe_timeout)),
        ("enable_channels", json!(playlist.enable_channels)),
        ("enable_vod_channels", json!(playlist.enable_vod_channels)),
        ("enable_series", json!(playlist.enable_series)),
        (
            "auto_fetch_series_metadata",
            json!(playlist.auto_fetch_series_metadata.unwrap_or_default()),
        ),
        (
            "auto_sync_series_stream_files",
            json!(playlist.auto_sync_series_stream_files),
        ),
        (
            "include_series_in_m3u",
            json!(playlist.include_series_in_m3u.unwrap_or_default()),
        ),
        ("preserve_series_metadata", json!(playlist.preserve_series_metadata)),
        ("auto_fetch_vod_metadata", json!(playlist.auto_fetch_vod_metadata)),
        ("auto_sync_vod_stream_files", json!(playlist.auto_sync_vod_stream_files)),
        (
            "include_vod_in_m3u",
            json!(playlist.include_vod_in_m3u.unwrap_or_default()),
        ),
        ("preserve_vod_metadata", json!(playlist.preserve_vod_metadata)),
        (
            "prefer_media_server_sources",
            json!(playlist.prefer_media_server_sources),
        ),
    ];
    values.extend(columns.into_iter().map(|(name, value)| (name.to_owned(), value)));
    values
}

/// A provider's groups or categories to pick from, in a table (the `ModalTableSelect`s over
/// `SourceGroupsTable` and `SourceCategoriesTable`), stored by name. `path` is the route that
/// pages them, under the source's.
fn picker(
    playlist: &Playlist,
    name: &str,
    label: &str,
    path: &str,
    custom: &BTreeMap<String, String>,
    (button, heading): (&str, &str),
) -> Field {
    let picked = playlist
        .import_prefs
        .as_ref()
        .and_then(|prefs| prefs.get(name))
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let labels = picked
        .into_iter()
        .map(|name| {
            let label = label_for(&name, custom);
            (name, label)
        })
        .collect();
    Field::table_select(
        name,
        label,
        format!("{}/{path}", super::sources::record_path(playlist)),
        vec![
            TableSelectColumn::new(
                "name",
                if path == "source-categories" {
                    "Category Name"
                } else {
                    "Group Name"
                },
            )
            .sortable(),
        ],
        labels,
        button,
        heading,
    )
}

/// The custom names of the playlist's imported groups of `kind`, by their provider name.
async fn group_names(playlist_id: i64, kind: &str) -> laravel::Result<BTreeMap<String, String>> {
    Ok(Group::query()
        .filter(Group::playlist_id.eq(playlist_id) & Group::kind.eq(kind) & Group::deleted_at.is_null())
        .get()
        .await?
        .into_iter()
        .filter_map(|group| Some((group.name_internal?, group.name?)))
        .collect())
}

/// The custom names of the playlist's imported categories, by their provider name.
async fn category_names(playlist_id: i64) -> laravel::Result<BTreeMap<String, String>> {
    Ok(Category::query()
        .filter(Category::playlist_id.eq(playlist_id))
        .get()
        .await?
        .into_iter()
        .filter_map(|category| Some((category.name_internal?, category.name?)))
        .collect())
}

/// `SourceGroup::labelWithProviderName()`: a renamed group's custom name, with the provider's.
fn label_for(name: &str, custom: &BTreeMap<String, String>) -> String {
    match custom.get(name) {
        Some(custom) if !custom.is_empty() && custom != name => {
            let custom: &str = custom;
            lang::trans(":name (provider: :provider)", &[("name", &custom), ("provider", &name)])
        }
        _ => name.to_owned(),
    }
}

/// The provider names a search matches by their custom name too (`SourceGroupsTable`'s
/// `orWhereExists`).
fn renamed_matches(custom: &BTreeMap<String, String>, search: &str) -> Vec<String> {
    let search = search.to_lowercase();
    custom
        .iter()
        .filter(|(_, name)| name.to_lowercase().contains(&search))
        .map(|(internal, _)| internal.clone())
        .collect()
}

/// A page of the table, from the provider names it holds.
fn rows(names: Vec<String>, custom: &BTreeMap<String, String>, total: u64) -> TableSelectPage {
    TableSelectPage {
        rows: names
            .into_iter()
            .map(|name| {
                let label = label_for(&name, custom);
                TableSelectRow {
                    cells: BTreeMap::from([("name".to_owned(), label.clone())]),
                    value: name,
                    label,
                }
            })
            .collect(),
        total,
    }
}

/// `SourceGroupsTable`: the provider's live or VOD groups, searched by their provider or custom
/// name, sorted by name, and filtered by what's picked.
pub async fn source_groups(
    user: laravel::auth::Authenticated<crate::models::User>,
    Params((record, kind)): Params<(String, String)>,
    Valid(query): Valid<TableSelectQuery>,
) -> laravel::Result<Json<TableSelectPage>> {
    let playlist = super::sources::find_or_new(&user, &record).await?;
    laravel::abort_unless(kind == "live" || kind == "vod", 404)?;
    let custom = group_names(playlist.id, &kind).await?;
    let mut builder =
        SourceGroup::query().filter(SourceGroup::playlist_id.eq(playlist.id) & SourceGroup::kind.eq(kind.as_str()));
    if let Some(search) = query.search() {
        builder = builder
            .filter(SourceGroup::name.contains(search) | SourceGroup::name.is_in(renamed_matches(&custom, search)));
    }
    builder = match query.picked() {
        Picked::Only => builder.filter(SourceGroup::name.is_in(query.picked.clone())),
        Picked::Not => builder.filter(SourceGroup::name.is_not_in(query.picked.clone())),
        Picked::All => builder,
    };
    builder = if query.sort_by(&["name"]).is_some() && query.descending {
        builder.order_by(SourceGroup::name.desc())
    } else {
        builder.order_by(SourceGroup::name.asc())
    };
    let page = builder
        .order_by(SourceGroup::id.asc())
        .paginate(query.per_page())
        .page(Some(query.page))
        .await?;
    let total = page.total() as u64;
    let names = page.into_items().into_iter().map(|group| group.name).collect();
    Ok(Json(rows(names, &custom, total)))
}

/// `SourceCategoriesTable`: the provider's series categories, as `source_groups`.
pub async fn source_categories(
    user: laravel::auth::Authenticated<crate::models::User>,
    Params(record): Params<String>,
    Valid(query): Valid<TableSelectQuery>,
) -> laravel::Result<Json<TableSelectPage>> {
    let playlist = super::sources::find_or_new(&user, &record).await?;
    let custom = category_names(playlist.id).await?;
    let mut builder = SourceCategory::query().filter(SourceCategory::playlist_id.eq(playlist.id));
    if let Some(search) = query.search() {
        builder = builder.filter(
            SourceCategory::name.contains(search) | SourceCategory::name.is_in(renamed_matches(&custom, search)),
        );
    }
    builder = match query.picked() {
        Picked::Only => builder.filter(SourceCategory::name.is_in(query.picked.clone())),
        Picked::Not => builder.filter(SourceCategory::name.is_not_in(query.picked.clone())),
        Picked::All => builder,
    };
    builder = if query.sort_by(&["name"]).is_some() && query.descending {
        builder.order_by(SourceCategory::name.desc())
    } else {
        builder.order_by(SourceCategory::name.asc())
    };
    let page = builder
        .order_by(SourceCategory::id.asc())
        .paginate(query.per_page())
        .page(Some(query.page))
        .await?;
    let total = page.total() as u64;
    let names = page.into_items().into_iter().map(|category| category.name).collect();
    Ok(Json(rows(names, &custom, total)))
}

/// Options from `(value, label)` pairs.
fn options(pairs: &[(&str, &str)]) -> Vec<Choice> {
    pairs.iter().map(|(value, label)| Choice::new(value, label)).collect()
}

/// The rule columns' items, as the form edits them.
pub(super) fn rule_values(playlist: &Playlist) -> Vec<(String, Value)> {
    [
        ("url_find_replace_rules", &playlist.url_find_replace_rules),
        ("find_replace_rules", &playlist.find_replace_rules),
        ("channel_enable_rules", &playlist.channel_enable_rules),
        ("sort_alpha_config", &playlist.sort_alpha_config),
    ]
    .into_iter()
    .map(|(name, rules)| (name.to_owned(), json!(crate::playlist::output::items(rules.as_ref()))))
    .collect()
}

/// A rule card's "Enabled" switch.
fn enabled() -> Field {
    Field::toggle("enabled", "Enabled").on()
}

/// URL Find & Replace Preprocessing: rules run on each stream URL as it's imported.
fn url_rules_section() -> FormSection {
    FormSection::new(
        Some("URL Find & Replace Preprocessing"),
        vec![
            Field::repeater(
                "url_find_replace_rules",
                "URL Find & Replace Rule",
                vec![
                    Field::text("name", "Rule Name")
                        .required()
                        .placeholder("e.g. Fix https on port 80")
                        .column_span_full(),
                    Field::text("find", "String to find")
                        .required()
                        .label_when("use_regex", true, "Pattern to find")
                        .placeholder("https://")
                        .placeholder_when("use_regex", true, "^https://(.*):80/")
                        .column_span(2)
                        .regex_tester(
                            RegexTester::new("ui", "urls")
                                .applies(Some("replace_with"))
                                .visible_when_equals("use_regex", true),
                        ),
                    Field::text("replace_with", "Replace with")
                        .placeholder("Leave empty to remove")
                        .column_span(2),
                    enabled(),
                    Field::toggle("use_regex", "Use regex for URL find & replace"),
                ],
                4,
            )
            .repeater_items(
                "Add URL find & replace rule",
                &["name"],
                "New rule",
                BTreeMap::from([
                    ("enabled".to_owned(), json!(true)),
                    ("use_regex".to_owned(), json!(false)),
                ]),
            )
            .reorderable()
            .disabled_by("enabled")
            .column_span_full(),
        ],
    )
    .description("Define find & replace rules that run against each provider stream URL during import, before channels are saved. Useful for cleaning up malformed provider URLs (e.g. fixing a wrong scheme or port). Rules execute in order and only affect newly imported data - existing channel URLs are not modified until the next sync.")
}

/// Find & Replace Rules, Auto Enable/Disable Rules and Sort Alpha Configs, which run after
/// each sync.
pub(super) async fn rules_sections(playlist: &Playlist) -> laravel::Result<Vec<FormSection>> {
    let channel_columns = [("title", "Channel Title"), ("name", "Channel Name (tvg-name)")];
    let find_replace = Field::repeater(
        "find_replace_rules",
        "",
        vec![
            Field::text("name", "Rule Name")
                .required()
                .placeholder("e.g. Remove country prefix")
                .column_span(2),
            Field::select(
                "target",
                "Target",
                [
                    ("channels", "Live Channels"),
                    ("vod_channels", "VOD Channels"),
                    ("groups", "Live Groups"),
                    ("vod_groups", "VOD Groups"),
                    ("series", "Series"),
                    ("categories", "Series Categories"),
                ]
                .map(|(value, label)| (value.to_owned(), label.to_owned())),
            )
            .required()
            .sets_on_change(None, &[("column", json!("title"))])
            .sets_on_change(Some(json!("groups")), &[("column", json!("name"))])
            .sets_on_change(Some(json!("vod_groups")), &[("column", json!("name"))])
            .sets_on_change(Some(json!("categories")), &[("column", json!("name"))])
            .sets_on_change(Some(json!("series")), &[("column", json!("name"))]),
            Field::select(
                "column",
                "Column to modify",
                channel_columns.map(|(value, label)| (value.to_owned(), label.to_owned())),
            )
            .required()
            .options_when(
                "target",
                "series",
                options(&[("name", "Series Name"), ("genre", "Genre"), ("plot", "Plot")]),
            )
            .options_when("target", "groups", options(&[("name", "Group Name")]))
            .options_when("target", "vod_groups", options(&[("name", "Group Name")]))
            .options_when("target", "categories", options(&[("name", "Category Name")]))
            .options_when(
                "target",
                "vod_channels",
                options(&[
                    ("title", "Channel Title"),
                    ("name", "Channel Name (tvg-name)"),
                    ("info->description", "Description (metadata)"),
                    ("info->genre", "Genre (metadata)"),
                ]),
            ),
            Field::text("find_replace", "Pattern to find")
                .required()
                .label_when("use_regex", false, "String to find")
                .placeholder("^(US- |UK- |CA- )")
                .placeholder_when("use_regex", false, "US -")
                .column_span(2)
                .regex_tester(
                    RegexTester::new("ui", "")
                        .samples_from("target", "channels")
                        .applies(Some("replace_with"))
                        .visible_when_equals("use_regex", true),
                ),
            Field::text("replace_with", "Replace with")
                .placeholder("Leave empty to remove")
                .column_span(2),
            enabled(),
            Field::toggle("use_regex", "Use Regex").on(),
        ],
        4,
    )
    .repeater_items(
        "Add find & replace rule",
        &["name"],
        "New rule",
        BTreeMap::from([
            ("enabled".to_owned(), json!(true)),
            ("target".to_owned(), json!("channels")),
            ("column".to_owned(), json!("title")),
            ("use_regex".to_owned(), json!(true)),
        ]),
    )
    .reorderable()
    .disabled_by("enabled")
    .column_span_full();

    let enable_rules = Field::repeater(
        "channel_enable_rules",
        "Auto enable/disable rules",
        vec![
            Field::text("name", "Rule Name")
                .required()
                .placeholder("e.g. Disable idle event channels")
                .column_span(2),
            Field::select(
                "target",
                "Target",
                [("channels", "Live Channels"), ("vod_channels", "VOD Channels")]
                    .map(|(value, label)| (value.to_owned(), label.to_owned())),
            )
            .required(),
            Field::select(
                "column",
                "Column to match",
                channel_columns.map(|(value, label)| (value.to_owned(), label.to_owned())),
            )
            .required(),
            Field::select(
                "action",
                "Action",
                [
                    ("enable", "Enable matching channels"),
                    ("disable", "Disable matching channels"),
                ]
                .map(|(value, label)| (value.to_owned(), label.to_owned())),
            )
            .required(),
            Field::text("pattern", "Pattern to match")
                .required()
                .placeholder("e.g. NO EVENT")
                .column_span(3)
                .regex_tester(
                    RegexTester::new("ui", "")
                        .samples_from("target", "channels")
                        .applies(None),
                ),
            enabled(),
        ],
        4,
    )
    .repeater_items(
        "Add enable/disable rule",
        &["name"],
        "New rule",
        BTreeMap::from([
            ("enabled".to_owned(), json!(true)),
            ("target".to_owned(), json!("channels")),
            ("column".to_owned(), json!("title")),
            ("action".to_owned(), json!("disable")),
        ]),
    )
    .reorderable()
    .disabled_by("enabled")
    .column_span_full();

    // `pluck('name', 'name')`: each name once, sorted
    let with_all = |all: &str, names: Vec<String>| {
        let mut choices = vec![Choice::new("all", all)];
        let mut seen = BTreeSet::new();
        choices.extend(
            names
                .into_iter()
                .filter(|name| seen.insert(name.clone()))
                .map(|name| Choice::new(&name, &name)),
        );
        choices
    };
    let source_groups = |kind: &'static str| {
        SourceGroup::query()
            .filter(SourceGroup::playlist_id.eq(playlist.id) & SourceGroup::kind.eq(kind))
            .order_by(SourceGroup::name.asc())
            .pluck(SourceGroup::name)
    };
    let live_groups = with_all("All groups", source_groups("live").await?);
    let vod_groups = with_all("All groups", source_groups("vod").await?);
    let categories = with_all(
        "All categories",
        SourceCategory::query()
            .filter(SourceCategory::playlist_id.eq(playlist.id))
            .order_by(SourceCategory::name.asc())
            .pluck(SourceCategory::name)
            .await?,
    );
    let alpha = [
        ("title", "Title (or override if set)"),
        ("name", "Name (or override if set)"),
        ("stream_id", "ID (or override if set)"),
        ("channel", "Channel No."),
    ];
    let mut vod_columns = options(&alpha);
    vod_columns.extend(options(&[("release_date", "Release Date"), ("rating", "Rating")]));
    let mut column = Field::select(
        "column",
        "Sort By",
        alpha.map(|(value, label)| (value.to_owned(), label.to_owned())),
    )
    .required()
    .column_span(2)
    .options_when(
        "target",
        "series_categories",
        options(&[
            ("release_date", "Release Date"),
            ("recent_activity", "Most Recent Activity"),
            ("rating", "Rating"),
        ]),
    )
    .options_when("target", "vod_groups", vod_columns)
    .sets_on_change(None, &[("sort", json!("ASC"))]);
    // Newest or best rated first
    for descending in ["release_date", "recent_activity", "rating"] {
        column = column.sets_on_change(Some(json!(descending)), &[("sort", json!("DESC"))]);
    }
    let sort_alpha = Field::repeater(
        "sort_alpha_config",
        "",
        vec![
            Field::select(
                "target",
                "Target",
                [
                    ("live_groups", "Live Groups"),
                    ("vod_groups", "VOD Groups"),
                    ("series_categories", "Series Categories"),
                ]
                .map(|(value, label)| (value.to_owned(), label.to_owned())),
            )
            .required()
            .sets_on_change(
                None,
                &[
                    ("group", json!(["all"])),
                    ("column", json!("title")),
                    ("sort", json!("ASC")),
                ],
            )
            .sets_on_change(
                Some(json!("series_categories")),
                &[("column", json!("release_date")), ("sort", json!("DESC"))],
            ),
            Field::multi_select("group", "Groups", live_groups)
                .label_when("target", "series_categories", "Categories")
                .options_when("target", "vod_groups", vod_groups)
                .options_when("target", "series_categories", categories)
                .column_span(3),
            column,
            Field::select(
                "sort",
                "Sort Order",
                [("ASC", "A to Z or 0 to 9"), ("DESC", "Z to A or 9 to 0")]
                    .map(|(value, label)| (value.to_owned(), label.to_owned())),
            )
            .required()
            .column_span(2),
            enabled(),
        ],
        4,
    )
    .repeater_items(
        "Add sort config",
        &["target", "group"],
        "New rule",
        BTreeMap::from([
            ("enabled".to_owned(), json!(true)),
            ("target".to_owned(), json!("live_groups")),
            ("group".to_owned(), json!(["all"])),
            ("column".to_owned(), json!("title")),
            ("sort".to_owned(), json!("ASC")),
        ]),
    )
    .item_label_joined()
    .reorderable()
    .disabled_by("enabled")
    .column_span_full();

    Ok(vec![
        FormSection::new(Some("Find & Replace Rules"), vec![find_replace])
            .description("Define find & replace rules that automatically run after each playlist sync. Rules execute in order."),
        FormSection::new(Some("Auto Enable/Disable Rules"), vec![enable_rules])
            .description(r#"Automatically enable or disable channels whose title or name matches a regex pattern, re-evaluated after each playlist sync. Rules run in order and the last matching rule wins; channels matching no rule keep their current state. Useful for event channels that providers rename between syncs (e.g. disable "NO EVENT" placeholders)."#),
        FormSection::new(Some("Sort Alpha Configs"), vec![sort_alpha])
            .description("Define sort configurations that automatically run after each playlist sync. Configurations execute in order."),
    ])
}

/// A text input's value, empty as null (`ConvertEmptyStringsToNull`).
fn filled(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|value| !value.is_empty())
}

/// `ValidRegexPattern` while the `use_regex` toggle beside the field is on: the pattern (or
/// each of a list's) compiles as the import wraps it.
pub(super) struct ValidRegexWhenToggled;

impl ValidationRule for ValidRegexWhenToggled {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        if !matches!(field.get("use_regex"), Some(InputValue::Bool(true))) {
            return Ok(());
        }
        valid_patterns(field)
    }
}

/// `ValidRegexPattern`: the pattern (or each of a list's) compiles as the import wraps it.
pub(super) struct ValidRegexPattern;

impl ValidationRule for ValidRegexPattern {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        valid_patterns(field)
    }
}

/// `ValidRegexPattern::validate()`: the first pattern that doesn't compile, rejected.
fn valid_patterns(field: &InputField<'_>) -> Result<(), RuleError> {
    let patterns = match field.value {
        Some(InputValue::Array(items)) => items.iter().filter_map(InputValue::as_str).collect(),
        Some(value) => value.as_str().into_iter().collect::<Vec<_>>(),
        None => Vec::new(),
    };
    for pattern in patterns.into_iter().filter(|pattern| !pattern.is_empty()) {
        if Pattern::from_user_input(pattern, "u").is_err() {
            return Err(field.reject(
                Message::new("The pattern \":pattern\" is not a valid regular expression.").with("pattern", pattern),
            ));
        }
    }
    Ok(())
}

/// A URL find & replace rule.
#[laravel::input]
pub struct UrlRule {
    enabled: Option<bool>,
    #[validate(required, max_length(255), label = "Rule Name")]
    name: Option<String>,
    use_regex: Option<bool>,
    #[validate(required, ValidRegexWhenToggled, label = "String to find")]
    find: Option<String>,
    replace_with: Option<String>,
}

/// The URL rules as stored.
pub(super) fn url_rules(rules: &[UrlRule]) -> Value {
    Value::Array(
        rules
            .iter()
            .map(|rule| {
                json!({
                    "enabled": rule.enabled.unwrap_or(true),
                    "name": filled(&rule.name),
                    "use_regex": rule.use_regex.unwrap_or(false),
                    "find": filled(&rule.find),
                    "replace_with": filled(&rule.replace_with),
                })
            })
            .collect(),
    )
}

/// A find & replace rule.
#[laravel::input]
pub struct FindReplaceRule {
    enabled: Option<bool>,
    #[validate(required, max_length(255), label = "Rule Name")]
    name: Option<String>,
    #[validate(
        required,
        one_of("channels", "vod_channels", "groups", "vod_groups", "series", "categories"),
        label = "Target"
    )]
    target: Option<String>,
    #[validate(
        required,
        one_of("title", "name", "genre", "plot", "info->description", "info->genre"),
        label = "Column to modify"
    )]
    column: Option<String>,
    use_regex: Option<bool>,
    #[validate(required, label = "Pattern to find")]
    find_replace: Option<String>,
    replace_with: Option<String>,
}

/// The find & replace rules as stored.
pub(super) fn find_replace_rules(rules: &[FindReplaceRule]) -> Value {
    Value::Array(
        rules
            .iter()
            .map(|rule| {
                json!({
                    "enabled": rule.enabled.unwrap_or(true),
                    "name": filled(&rule.name),
                    "target": rule.target,
                    "column": rule.column,
                    "use_regex": rule.use_regex.unwrap_or(true),
                    "find_replace": filled(&rule.find_replace),
                    "replace_with": filled(&rule.replace_with),
                })
            })
            .collect(),
    )
}

/// An auto enable/disable rule.
#[laravel::input]
pub struct EnableRule {
    enabled: Option<bool>,
    #[validate(required, max_length(255), label = "Rule Name")]
    name: Option<String>,
    #[validate(required, one_of("channels", "vod_channels"), label = "Target")]
    target: Option<String>,
    #[validate(required, one_of("title", "name"), label = "Column to match")]
    column: Option<String>,
    #[validate(required, one_of("enable", "disable"), label = "Action")]
    action: Option<String>,
    #[validate(required, label = "Pattern to match")]
    pattern: Option<String>,
}

/// The auto enable/disable rules as stored.
pub(super) fn enable_rules(rules: &[EnableRule]) -> Value {
    Value::Array(
        rules
            .iter()
            .map(|rule| {
                json!({
                    "enabled": rule.enabled.unwrap_or(true),
                    "name": filled(&rule.name),
                    "target": rule.target,
                    "column": rule.column,
                    "action": rule.action,
                    "pattern": filled(&rule.pattern),
                })
            })
            .collect(),
    )
}

/// A sort config.
#[laravel::input]
pub struct SortConfig {
    enabled: Option<bool>,
    #[validate(required, one_of("live_groups", "vod_groups", "series_categories"), label = "Target")]
    target: Option<String>,
    group: Option<Vec<String>>,
    #[validate(
        required,
        one_of("title", "name", "stream_id", "channel", "release_date", "recent_activity", "rating"),
        label = "Sort By"
    )]
    column: Option<String>,
    #[validate(required, one_of("ASC", "DESC"), label = "Sort Order")]
    sort: Option<String>,
}

/// The sort configs as stored.
pub(super) fn sort_configs(configs: &[SortConfig]) -> Value {
    Value::Array(
        configs
            .iter()
            .map(|config| {
                json!({
                    "enabled": config.enabled.unwrap_or(true),
                    "target": config.target,
                    "group": config.group.clone().unwrap_or_default(),
                    "column": config.column,
                    "sort": config.sort,
                })
            })
            .collect(),
    )
}

/// `auto_merge_config`'s switches the form edits, flat, and their values when unset.
pub(super) const AUTO_MERGE_TOGGLES: [(&str, bool); 9] = [
    ("merge_vod", false),
    ("merge_series", false),
    ("check_resolution", false),
    ("force_complete_remerge", false),
    ("new_channels_only", true),
    ("prefer_catchup_as_primary", false),
    ("exclude_disabled_groups", false),
    ("scrubber_aware_master_selection", false),
    ("fallback_name_matching_enabled", false),
];

/// `PRIORITY_ATTRIBUTES`: what the merge may rank a master by.
const PRIORITY_ATTRIBUTES: [(&str, &str); 6] = [
    ("playlist_priority", "📋 Playlist Priority (from failover list order)"),
    ("group_priority", "📁 Group Priority (from weights above)"),
    ("catchup_support", "⏪ Catch-up/Replay Support"),
    ("resolution", "📺 Resolution (requires stream analysis)"),
    ("codec", "🎬 Codec Preference (HEVC/H264)"),
    ("keyword_match", "🏷️ Keyword Match"),
];

/// The user's playlists to merge from, by name (`Playlist::where('user_id')->pluck('name', 'id')`).
pub(super) async fn merge_playlist_choices(user_id: Option<i64>) -> laravel::Result<Vec<Choice>> {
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
async fn merge_group_choices(user_id: Option<i64>) -> laravel::Result<Vec<Choice>> {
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

/// Auto-Merge Processing: what merges after each sync, from which playlists, and how a master
/// is picked. Its groups show once something merges.
async fn auto_merge_sections(playlist: &Playlist) -> laravel::Result<Vec<FormSection>> {
    let merges_nothing = [
        ("auto_merge_channels_enabled", json!(false)),
        ("merge_vod", json!(false)),
        ("merge_series", json!(false)),
    ];
    let merges_no_channels = [
        ("auto_merge_channels_enabled", json!(false)),
        ("merge_vod", json!(false)),
    ];
    let playlists = merge_playlist_choices(playlist.user_id).await?;
    let pairs = |choices: &[Choice]| -> Vec<(String, String)> {
        choices
            .iter()
            .map(|choice| (choice.value.clone(), choice.label.clone()))
            .collect()
    };

    Ok(vec![
        FormSection::new(
            Some("Auto-Merge Processing"),
            vec![
                Field::toggle("auto_merge_channels_enabled", "Live channels").help("Match Live channels by stream ID."),
                Field::toggle("merge_vod", "VOD channels").help("Match movies by the VOD Merge key below."),
                Field::toggle("merge_series", "Series")
                    .info("Series without a TMDB or TVDB ID never match. Disabled series only get IDs when Auto-lookup scope (under TMDB Auto-lookup Settings) is All new or Both, or after Fetch TMDB Metadata, so check that for backup playlists. You can also link series by hand on the Series edit page. Disabled series used as failovers still have their episodes fetched.")
                    .help("Match series by TMDB or TVDB ID, then link their episodes."),
            ],
        )
        .description("After each sync, link duplicates across your playlists as failovers. Turn on each type of content you want merged.")
        .columns(3),
        FormSection::new(
            Some("Merge sources"),
            vec![
                Field::select("preferred_playlist_id", "Preferred Playlist (optional)", pairs(&playlists))
                    .placeholder("Use this playlist only")
                    .column_span_full()
                    .help("If set, channels, movies, and series from this playlist are preferred as master during merge. Leave empty to prefer this playlist."),
                Field::repeater(
                    "failover_playlists",
                    "Additional Failover Playlists (optional)",
                    vec![
                        Field::select("playlist_failover_id", "Failover Playlist", pairs(&playlists))
                            .required(),
                    ],
                    1,
                )
                .repeater_items("Add failover playlist", &["playlist_failover_id"], "Failover Playlist", BTreeMap::new())
                .reorderable()
                .column_span_full()
                .help("Playlists to take failovers from, in order. Leave empty to only merge duplicates within this playlist."),
            ],
        )
        .hidden_when_all(&merges_nothing),
        FormSection::new(
            Some("VOD matching"),
            vec![
                Field::select(
                    "merge_key",
                    "VOD Merge key",
                    [("stream_id", "Stream ID (default)"), ("tmdb_id", "TMDB ID")]
                        .map(|(value, label)| (value.to_owned(), label.to_owned())),
                )
                .required()
                .help("Use TMDB ID to merge the same movie across providers when stream IDs differ. VOD channels without a TMDB ID are skipped."),
            ],
        )
        .visible_when("merge_vod"),
        FormSection::new(
            Some("Live and VOD merge behavior"),
            vec![
                Field::tags("regex_patterns", "Regex merge patterns", &[])
                    .placeholder(r"/^BBC\s*One$/i")
                    .info("Each pattern matches channels by title or name, grouping them as master + failovers. The highest-scoring match becomes the master. Use PHP regex syntax, e.g. /^CCTV[-]?1$/i")
                    .help("Regex patterns for failover grouping. Useful when the same channel has different names within and across providers."),
                Field::toggle("check_resolution", "Prioritize by resolution")
                    .hint("⚠️ IPTV WARNING: This will analyze each stream to determine resolution, which may cause rate limiting or blocking with IPTV providers.")
                    .help("When enabled, channels with higher resolution will be prioritized as master."),
                Field::toggle("force_complete_remerge", "Force complete re-merge")
                    .hint("This will re-evaluate ALL existing failover relationships on each sync.")
                    .help("When enabled, all channels will be re-evaluated during merge, including existing failover relationships."),
                Field::toggle("new_channels_only", "Merge only new channels")
                    .on()
                    .hint("When enabled, only newly synced channels will be merged. Disable to re-process all channels on each sync."),
                Field::toggle("auto_merge_deactivate_failover", "Deactivate failover channels")
                    .hint("When enabled, channels that become failovers will be automatically disabled."),
                Field::toggle("prefer_catchup_as_primary", "Prefer catch-up as primary")
                    .hint("When enabled, channels with catch-up enabled will be selected as the master when available."),
                Field::toggle("exclude_disabled_groups", "Exclude disabled groups from master selection")
                    .hint("Channels from disabled groups will never be selected as master, only as failovers."),
                Field::toggle("scrubber_aware_master_selection", "Scrubber-aware master selection")
                    .hint("When enabled, channels confirmed dead by the scrubber are excluded from master selection. Leave disabled to allow all channels to be eligible as master (default behavior).")
                    .help("When enabled, channels confirmed dead by the scrubber are excluded from master selection."),
            ],
        )
        .hidden_when_all(&merges_no_channels)
        .columns(2),
        FormSection::new(
            Some("Fallback matching for channels without IDs"),
            vec![
                Field::toggle("fallback_name_matching_enabled", "Enable name or alias fallback")
                    .help("Only channels without a usable stream ID are matched by name or alias. Quality labels such as HD, FHD, UHD and 4K are not removed automatically to avoid merging SD and HD variants by accident."),
                Field::select(
                    "fallback_name_matching_mode",
                    "Fallback match mode",
                    [
                        ("normalized_name", "Exact normalized name only"),
                        ("alias_rules", "Alias rules only"),
                        ("normalized_name_and_alias_rules", "Normalized name and alias rules"),
                    ]
                    .map(|(value, label)| (value.to_owned(), label.to_owned())),
                )
                .required()
                .visible_when("fallback_name_matching_enabled"),
                Field::repeater(
                    "fallback_alias_rules",
                    "Fallback alias groups",
                    vec![
                        Field::text("label", "Group label")
                            .required()
                            .placeholder(r#"e.g. "BBC One variants"#),
                        Field::tags("aliases", "Aliases", &[])
                            .placeholder(r#"e.g. "BBC One, BBC 1, BBC1, BBC One HD"#),
                    ],
                    2,
                )
                .repeater_items("Add", &["label"], "New", BTreeMap::new())
                .column_span_full()
                .visible_when("fallback_name_matching_enabled")
                .help("Add aliases that should deliberately merge together. Duplicate aliases across groups are ignored to avoid bridging groups."),
            ],
        )
        .hidden_when_all(&merges_no_channels)
        .columns(2),
        FormSection::new(
            Some("Advanced Priority Scoring (optional)"),
            vec![
                Field::select(
                    "prefer_codec",
                    "Preferred Codec",
                    [
                        ("hevc", "HEVC / H.265 (smaller file size)"),
                        ("h264", "H.264 / AVC (better compatibility)"),
                    ]
                    .map(|(value, label)| (value.to_owned(), label.to_owned())),
                )
                .placeholder("No preference")
                .help("Prioritize channels with a specific video codec."),
                Field::tags("priority_keywords", "Priority Keywords", &[])
                    .placeholder("Add keyword...")
                    .help(r#"Channels with these keywords in their name will be prioritized (e.g., "RAW", "LOCAL", "HD")."#),
                Field::repeater(
                    "group_priorities",
                    "Group Priority Weights",
                    vec![
                        Field::select("group_id", "Group", pairs(&merge_group_choices(playlist.user_id).await?))
                            .required(),
                        Field::number("weight", "Weight", Some(1), Some(1000))
                            .required()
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
                Field::repeater(
                    "priority_attributes",
                    "Priority Order",
                    vec![
                        Field::select(
                            "attribute",
                            "Attribute",
                            PRIORITY_ATTRIBUTES.map(|(value, label)| (value.to_owned(), label.to_owned())),
                        )
                        .required(),
                    ],
                    1,
                )
                .repeater_items("Add priority attribute", &["attribute"], "New", BTreeMap::new())
                .reorderable()
                .column_span_full()
                .help("Drag to reorder priority attributes. First attribute has highest priority. Leave empty for default order."),
            ],
        )
        .hidden_when_all(&merges_no_channels)
        .columns(2),
    ])
}

/// The Auto-Merge fields' values, from `auto_merge_config` (each unset one at its default)
/// and the columns beside it.
pub(super) fn auto_merge_values(playlist: &Playlist) -> Vec<(String, Value)> {
    let config = playlist.auto_merge_config.as_ref().filter(|config| config.is_object());
    let setting = |key: &str| {
        config
            .and_then(|config| config.get(key))
            .filter(|value| !value.is_null())
    };
    let text = |key: &str| setting(key).map_or_else(String::new, php_json::to_string);
    let list = |key: &str| crate::playlist::output::items(setting(key));
    let mut values = vec![
        (
            "auto_merge_channels_enabled".to_owned(),
            json!(playlist.auto_merge_channels_enabled),
        ),
        (
            "auto_merge_deactivate_failover".to_owned(),
            json!(playlist.auto_merge_deactivate_failover),
        ),
    ];
    for (key, default) in AUTO_MERGE_TOGGLES {
        values.push((key.to_owned(), json!(setting(key).map_or(default, php_json::truthy))));
    }
    let preferred = setting("preferred_playlist_id").filter(|id| php_json::truthy(id));
    values.push((
        "preferred_playlist_id".to_owned(),
        json!(preferred.map_or_else(String::new, php_json::to_string)),
    ));
    let merge_key = text("merge_key");
    values.push((
        "merge_key".to_owned(),
        json!(if merge_key.is_empty() {
            "stream_id".to_owned()
        } else {
            merge_key
        }),
    ));
    let mode = text("fallback_name_matching_mode");
    values.push((
        "fallback_name_matching_mode".to_owned(),
        json!(if mode.is_empty() {
            "normalized_name".to_owned()
        } else {
            mode
        }),
    ));
    values.push(("prefer_codec".to_owned(), json!(text("prefer_codec"))));
    for key in ["regex_patterns", "priority_keywords"] {
        let items: Vec<String> = list(key).iter().map(php_json::to_string).collect();
        values.push((key.to_owned(), json!(items)));
    }
    // The simple repeaters' values, stored bare or as `{key: value}`, as cards
    let cards = |key: &str, field: &str| -> Value {
        list(key)
            .iter()
            .map(|item| {
                let value = item.get(field).unwrap_or(item);
                json!({ (field): php_json::to_string(value) })
            })
            .collect()
    };
    values.push((
        "failover_playlists".to_owned(),
        cards("failover_playlists", "playlist_failover_id"),
    ));
    values.push((
        "priority_attributes".to_owned(),
        cards("priority_attributes", "attribute"),
    ));
    let priorities: Vec<Value> = list("group_priorities")
        .iter()
        .map(|item| json!({"group_id": php_json::to_string(&item["group_id"]), "weight": item["weight"]}))
        .collect();
    values.push(("group_priorities".to_owned(), json!(priorities)));
    let aliases: Vec<Value> = list("fallback_alias_rules")
        .iter()
        .map(|item| {
            let aliases: Vec<String> = crate::playlist::output::items(item.get("aliases"))
                .iter()
                .map(php_json::to_string)
                .collect();
            json!({"label": item.get("label").map(php_json::to_string), "aliases": aliases})
        })
        .collect();
    values.push(("fallback_alias_rules".to_owned(), json!(aliases)));
    values
}

/// A failover playlist (Filament's simple repeater's item).
#[laravel::input]
pub struct FailoverPlaylist {
    #[validate(required, label = "Failover Playlist")]
    pub(super) playlist_failover_id: Option<String>,
}

/// A fallback alias group.
#[laravel::input]
pub struct AliasGroup {
    #[validate(required, label = "Group label")]
    label: Option<String>,
    aliases: Option<Vec<String>>,
}

/// A group's priority weight.
#[laravel::input]
pub struct GroupPriority {
    #[validate(required, label = "Group")]
    pub(super) group_id: Option<String>,
    #[validate(required, min_value(1), max_value(1000), label = "Weight")]
    weight: Option<i64>,
}

/// A priority attribute.
#[laravel::input]
pub struct PriorityAttribute {
    #[validate(
        required,
        one_of(
            "playlist_priority",
            "group_priority",
            "catchup_support",
            "resolution",
            "codec",
            "keyword_match"
        ),
        label = "Attribute"
    )]
    attribute: Option<String>,
}

/// The failover playlists as stored: their ids, in order (the simple repeater's flat list).
pub(super) fn failover_playlists(items: &[FailoverPlaylist]) -> Value {
    items
        .iter()
        .filter_map(|item| item.playlist_failover_id.as_deref()?.parse::<i64>().ok())
        .map(Value::from)
        .collect()
}

/// The alias groups as stored.
pub(super) fn alias_groups(items: &[AliasGroup]) -> Value {
    items
        .iter()
        .map(|item| json!({"label": item.label, "aliases": item.aliases.clone().unwrap_or_default()}))
        .collect()
}

/// The group weights as stored (`dehydrateStateUsing()`): those with a group, as numbers.
pub(super) fn group_priorities(items: &[GroupPriority]) -> Value {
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
    pub(super) fn value(&self) -> Option<&str> {
        self.attribute.as_deref()
    }
}

/// The priority attributes as stored, in order (the simple repeater's flat list).
pub(super) fn priority_attributes(items: &[PriorityAttribute]) -> Value {
    items
        .iter()
        .filter_map(|item| item.attribute.clone())
        .map(Value::from)
        .collect()
}

/// The morph name of a custom playlist's tags (`Relation::morphMap()`).
const CUSTOM_PLAYLIST_MORPH: &str = "custom_playlist";

/// Groups (or categories) of the source to pick from, by id, named (`pluck('name', 'id')`
/// of those with a name).
async fn auto_add_group_choices(playlist_id: i64, kind: &str) -> laravel::Result<Vec<Choice>> {
    let named = |name: &Option<String>| name.as_deref().is_some_and(|name| !name.is_empty());
    if kind == "series_categories" {
        return Ok(Category::query()
            .filter(Category::playlist_id.eq(playlist_id))
            .order_by(Category::name.asc())
            .get()
            .await?
            .into_iter()
            .filter(|category| named(&category.name))
            .map(|category| Choice::new(&category.id.to_string(), category.name.as_deref().unwrap_or_default()))
            .collect());
    }
    let group_type = if kind == "vod_groups" { "vod" } else { "live" };
    Ok(Group::query()
        .filter(Group::playlist_id.eq(playlist_id) & Group::kind.eq(group_type))
        .order_by(Group::name.asc())
        .get()
        .await?
        .into_iter()
        .filter(|group| named(&group.name))
        .map(|group| Choice::new(&group.id.to_string(), group.name.as_deref().unwrap_or_default()))
        .collect())
}

/// A custom playlist's groups (`groupTags()`) or, for series, categories (`categoryTags()`),
/// by name.
async fn custom_playlist_tags(custom_playlist: &OutputCustomPlaylist, series: bool) -> laravel::Result<Vec<Choice>> {
    let tag_type = if series {
        format!("{}-category", custom_playlist.uuid)
    } else {
        custom_playlist.uuid.clone()
    };
    let names: Vec<Value> = db::table("tags")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .filter(
            col("taggables.taggable_type").eq(CUSTOM_PLAYLIST_MORPH)
                & col("taggables.taggable_id").eq(custom_playlist.id)
                & col("tags.type").eq(tag_type),
        )
        .order_by(col("tags.id").asc())
        .pluck("tags.name")
        .await?;
    let mut seen = BTreeSet::new();
    Ok(names
        .iter()
        .map(crate::playlist::output::alias::tag_name)
        .filter(|name| seen.insert(name.clone()))
        .map(|name| Choice::new(&name, &name))
        .collect())
}

/// A channel as the picker names it: its custom title, else its title, custom name or name.
fn channel_label(channel: &Channel) -> String {
    [
        &channel.title_custom,
        &channel.title,
        &channel.name_custom,
        &channel.name,
    ]
    .into_iter()
    .find_map(Clone::clone)
    .unwrap_or_default()
}

/// Auto-Add to Custom Playlist: rules syncing the source's groups into a custom playlist after
/// each sync.
async fn auto_add_section(playlist: &Playlist) -> laravel::Result<FormSection> {
    let user_id = playlist.user_id.unwrap_or_default();
    let custom_playlists = OutputCustomPlaylist::query()
        .filter(OutputCustomPlaylist::user_id.eq(user_id))
        .order_by(OutputCustomPlaylist::name.asc())
        .get()
        .await?;
    let mut category = Field::select("category", "Select Group", Vec::<(String, String)>::new())
        .column_span(2)
        .visible_when_equals("mode", "select")
        .hidden_when_all(&[("custom_playlist_id", json!(""))]);
    for custom_playlist in &custom_playlists {
        let id = custom_playlist.id.to_string();
        let groups = custom_playlist_tags(custom_playlist, false).await?;
        for kind in ["live_groups", "vod_groups"] {
            category = category.options_when_all(
                &[("custom_playlist_id", json!(id)), ("type", json!(kind))],
                groups.clone(),
            );
        }
        category = category.options_when_all(
            &[("custom_playlist_id", json!(id)), ("type", json!("series_categories"))],
            custom_playlist_tags(custom_playlist, true).await?,
        );
    }
    // The picked channels' names, for every rule's
    let picked: Vec<i64> = crate::playlist::output::items(playlist.auto_sync_to_custom_config.as_ref())
        .iter()
        .flat_map(|rule| crate::playlist::output::items(rule.get("channels")))
        .map(|id| php_json::int(&id))
        .collect();
    let labels: BTreeMap<String, String> = if picked.is_empty() {
        BTreeMap::new()
    } else {
        Channel::query()
            .filter(Channel::id.is_in(picked) & Channel::playlist_id.eq(playlist.id))
            .get()
            .await?
            .iter()
            .map(|channel| (channel.id.to_string(), channel_label(channel)))
            .collect()
    };
    let new_only = [("group_filter", json!("new_only"))];
    let series = [("type", json!("series_categories"))];
    let no_custom_playlist = [("custom_playlist_id", json!(""))];

    let rules = Field::repeater(
        "auto_sync_to_custom_config",
        "",
        vec![
            Field::select(
                "type",
                "Source Type",
                [
                    ("live_groups", "Live Groups"),
                    ("vod_groups", "VOD Groups"),
                    ("series_categories", "Series Categories"),
                ]
                .map(|(value, label)| (value.to_owned(), label.to_owned())),
            )
            .required()
            .sets_on_change(
                None,
                &[
                    ("groups", json!([])),
                    ("channels", json!([])),
                    ("channel_name_patterns", json!([])),
                    ("group_filter", json!("selected")),
                ],
            ),
            Field::select(
                "group_filter",
                "Group Filter",
                [("selected", "Selected Groups"), ("new_only", "New Groups Only")]
                    .map(|(value, label)| (value.to_owned(), label.to_owned())),
            )
            .required()
            .info(r#""New Groups Only" automatically syncs any group flagged as new (first import or re-added) into the Custom Playlist, without needing to select them manually."#)
            .hidden_when_all(&series)
            .sets_on_change(
                None,
                &[
                    ("groups", json!([])),
                    ("channels", json!([])),
                    ("channel_name_patterns", json!([])),
                ],
            ),
            Field::select(
                "custom_playlist_id",
                "Custom Playlist",
                custom_playlists
                    .iter()
                    .map(|custom_playlist| (custom_playlist.id.to_string(), custom_playlist.name.clone()))
                    .collect::<Vec<_>>(),
            )
            .required()
            .column_span(2)
            .sets_on_change(
                None,
                &[
                    ("mode", json!("original")),
                    ("category", json!("")),
                    ("new_category", json!("")),
                    ("groups", json!([])),
                ],
            ),
            Field::multi_select(
                "groups",
                "Groups",
                auto_add_group_choices(playlist.id, "live_groups").await?,
            )
            .options_when(
                "type",
                "vod_groups",
                auto_add_group_choices(playlist.id, "vod_groups").await?,
            )
            .options_when(
                "type",
                "series_categories",
                auto_add_group_choices(playlist.id, "series_categories").await?,
            )
            .column_span_full()
            .hidden_when_all(&new_only),
            Field::search_select(
                "channels",
                "Limit to Channels",
                format!("{}/auto-add-channels", super::sources::record_path(playlist)),
                &["groups"],
                labels,
            )
            .column_span(2)
            .visible_when_equals("group_filter", "selected")
            .hidden_when_all(&series)
            .help("Leave empty to include all channels in the selected groups."),
            Field::tags("channel_name_patterns", "Channel Name Patterns", &[])
                .placeholder("Regex, e.g. ^ESPN")
                .regex_tester(RegexTester::new("u", "channels"))
                .column_span(2)
                .visible_when_equals("group_filter", "selected")
                .hidden_when_all(&series)
                .info("Optional regex (case-sensitive, no delimiters). Only channels whose name matches, or that are picked, are synced. Leave empty to sync all."),
            Field::select(
                "sync_mode",
                "Sync Mode",
                [("full_sync", "Sync (add & remove)"), ("add_only", "Add only")]
                    .map(|(value, label)| (value.to_owned(), label.to_owned())),
            )
            .required()
            .column_span(2)
            .info(r#""Sync" adds new channels and removes channels no longer in the source group. "Add only" never removes channels from the Custom Playlist."#),
            Field::select(
                "mode",
                "Group Assignment",
                [
                    ("original", "Use original group name"),
                    ("select", "Select existing group"),
                    ("create", "Create new group"),
                ]
                .map(|(value, label)| (value.to_owned(), label.to_owned())),
            )
            .required()
            .column_span(2)
            .hidden_when_all(&no_custom_playlist),
            category,
            Field::text("new_category", "New Group Name")
                .column_span(2)
                .visible_when_equals("mode", "create")
                .hidden_when_all(&no_custom_playlist),
            Field::toggle("enabled", "Enabled").on().column_span_full(),
        ],
        4,
    )
    .repeater_items(
        "Add auto-add rule",
        &["type", "custom_playlist_id"],
        "New rule",
        BTreeMap::from([
            ("enabled".to_owned(), json!(true)),
            ("type".to_owned(), json!("live_groups")),
            ("group_filter".to_owned(), json!("selected")),
            ("groups".to_owned(), json!([])),
            ("custom_playlist_id".to_owned(), json!("")),
            ("channels".to_owned(), json!([])),
            ("channel_name_patterns".to_owned(), json!([])),
            ("sync_mode".to_owned(), json!("full_sync")),
            ("mode".to_owned(), json!("original")),
            ("category".to_owned(), json!("")),
            ("new_category".to_owned(), json!("")),
        ]),
    )
    .item_label_joined()
    .reorderable()
    .disabled_by("enabled")
    .column_span_full();

    Ok(FormSection::new(Some("Auto-Add to Custom Playlist"), vec![rules])
        .description("Configure groups to automatically sync into Custom Playlists after each successful sync. Each rule syncs the selected source group(s) into one Custom Playlist."))
}

/// The Auto-Add rules as the form edits them: ids as text, and each unset field at its
/// default.
pub(super) fn auto_add_values(playlist: &Playlist) -> Vec<(String, Value)> {
    let rules: Vec<Value> = crate::playlist::output::items(playlist.auto_sync_to_custom_config.as_ref())
        .iter()
        .map(|rule| {
            let field = |name: &str| rule.get(name).filter(|value| !value.is_null());
            let text = |name: &str, default: &str| field(name).map_or_else(|| default.to_owned(), php_json::to_string);
            let ids = |name: &str| -> Vec<String> {
                crate::playlist::output::items(field(name))
                    .iter()
                    .map(php_json::to_string)
                    .collect()
            };
            json!({
                "enabled": field("enabled").is_none_or(php_json::truthy),
                "type": text("type", "live_groups"),
                "group_filter": text("group_filter", "selected"),
                "groups": ids("groups"),
                "custom_playlist_id": text("custom_playlist_id", ""),
                "channels": ids("channels"),
                "channel_name_patterns": ids("channel_name_patterns"),
                "sync_mode": text("sync_mode", "full_sync"),
                "mode": text("mode", "original"),
                "category": text("category", ""),
                "new_category": text("new_category", ""),
            })
        })
        .collect();
    vec![("auto_sync_to_custom_config".to_owned(), json!(rules))]
}

/// An Auto-Add rule.
#[laravel::input]
pub struct AutoAddRule {
    enabled: Option<bool>,
    #[validate(
        required,
        one_of("live_groups", "vod_groups", "series_categories"),
        label = "Source Type"
    )]
    pub(super) r#type: Option<String>,
    #[validate(one_of("selected", "new_only"), label = "Group Filter")]
    pub(super) group_filter: Option<String>,
    pub(super) groups: Option<Vec<String>>,
    #[validate(required, label = "Custom Playlist")]
    pub(super) custom_playlist_id: Option<String>,
    pub(super) channels: Option<Vec<String>>,
    #[validate(ValidRegexPattern, label = "Channel Name Patterns")]
    channel_name_patterns: Option<Vec<String>>,
    #[validate(required, one_of("full_sync", "add_only"), label = "Sync Mode")]
    sync_mode: Option<String>,
    #[validate(required, one_of("original", "select", "create"), label = "Group Assignment")]
    pub(super) mode: Option<String>,
    pub(super) category: Option<String>,
    pub(super) new_category: Option<String>,
}

impl AutoAddRule {
    /// Whether it syncs the groups flagged new rather than those picked.
    pub(super) fn new_only(&self) -> bool {
        self.r#type.as_deref() != Some("series_categories") && self.group_filter.as_deref() == Some("new_only")
    }
}

/// Ids picked in a select, as numbers.
fn ids(values: Option<&Vec<String>>) -> Vec<i64> {
    values
        .into_iter()
        .flatten()
        .filter_map(|value| value.parse().ok())
        .collect()
}

/// The Auto-Add rules as stored, in order.
pub(super) fn auto_add_rules(rules: &[AutoAddRule]) -> Value {
    rules
        .iter()
        .map(|rule| {
            json!({
                "enabled": rule.enabled.unwrap_or(true),
                "type": rule.r#type,
                "group_filter": if rule.new_only() { "new_only" } else { "selected" },
                "groups": if rule.new_only() { Vec::new() } else { ids(rule.groups.as_ref()) },
                "custom_playlist_id": rule.custom_playlist_id.as_deref().and_then(|id| id.parse::<i64>().ok()),
                "channels": ids(rule.channels.as_ref()),
                "channel_name_patterns": rule.channel_name_patterns.clone().unwrap_or_default(),
                "sync_mode": rule.sync_mode,
                "mode": rule.mode,
                "category": filled(&rule.category),
                "new_category": filled(&rule.new_category),
            })
        })
        .collect()
}

/// The "Limit to Channels" search.
#[laravel::query]
pub struct ChannelSearch {
    search: Option<String>,
    groups: Option<Vec<String>>,
}

/// A found channel.
#[derive(serde::Serialize)]
pub struct FoundChannel {
    value: String,
    label: String,
}

/// "Limit to Channels"' search (`getSearchResultsUsing()`): the source's channels in the rule's
/// groups whose title or name holds the search, at most 50.
pub async fn auto_add_channels(
    user: laravel::auth::Authenticated<crate::models::User>,
    Params(record): Params<String>,
    Query(query): Query<ChannelSearch>,
) -> laravel::Result<Json<Vec<FoundChannel>>> {
    let playlist = super::sources::find_or_new(&user, &record).await?;
    let groups = ids(query.groups.as_ref());
    let search = query.search.unwrap_or_default();
    if groups.is_empty() {
        return Ok(Json(Vec::new()));
    }
    let channels = Channel::query()
        .filter(Channel::playlist_id.eq(playlist.id) & Channel::group_id.is_in(groups))
        .filter(db::any(
            ["title", "title_custom", "name", "name_custom"].map(|column| col(column).contains(search.as_str())),
        ))
        .order_by(Channel::title.asc())
        .limit(50)
        .get()
        .await?;
    Ok(Json(
        channels
            .iter()
            .map(|channel| FoundChannel {
                value: channel.id.to_string(),
                label: channel_label(channel),
            })
            .collect(),
    ))
}
