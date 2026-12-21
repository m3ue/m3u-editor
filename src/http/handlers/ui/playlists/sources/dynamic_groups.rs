//! The Processing tab's Dynamic Groups (TMDB) section (`getDynamicGroupRuleSchema()` in the
//! `dynamic_groups_config` repeater): rules that make virtual VOD and series groups from TMDB
//! lists, with the reclassify toggles beside them.

use std::collections::BTreeMap;

use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::validation::InvalidInput;
use serde_json::{Map, Value, json};

use crate::http::handlers::ui::resource::{
    Choice, Field, FormSection, PreviewBadge, PreviewList, PreviewPanel, Tone, natural,
};
use crate::media::tmdb::client::{MAX_PAGES, TV_NETWORKS};
use crate::models::Playlist;
use crate::support::settings::GeneralSettings;
use crate::support::{json as php_json, lang};

/// `config('feature.playlist_tmdb_dynamic_groups')`.
pub(in crate::http::handlers::ui) fn enabled() -> bool {
    crate::config::editor().tmdb_dynamic_groups_enabled()
}

/// `DynamicGroupResource::sourceLabelFor()`: a content type's TMDB lists.
pub(in crate::http::handlers::ui) fn sources(kind: &str) -> &'static [(&'static str, &'static str)] {
    if kind == "series" {
        &[
            ("trending", "Trending"),
            ("popular", "Popular"),
            ("top_genre", "Top Genre"),
            ("tmdb_network", "By TV Network"),
            ("provider", "By Streaming Service"),
        ]
    } else {
        &[
            ("trending", "Trending"),
            ("popular", "Popular"),
            ("now_playing", "In Theatres"),
            ("upcoming", "Coming Soon"),
            ("top_genre", "Top Genre"),
            ("provider", "By Streaming Service"),
        ]
    }
}

fn choices(pairs: &[(&str, &str)]) -> Vec<Choice> {
    pairs.iter().map(|(value, label)| Choice::new(value, label)).collect()
}

/// A select's options as `Field::select()` takes them.
fn pairs(choices: Vec<Choice>) -> Vec<(String, String)> {
    choices.into_iter().map(|choice| (choice.value, choice.label)).collect()
}

/// `CachedContentDispatchService::isEnabled()`.
async fn caching_enabled() -> laravel::Result<bool> {
    Ok(crate::proxy::cached::is_enabled(&GeneralSettings::load().await?))
}

pub(super) async fn section(playlist: &Playlist) -> laravel::Result<FormSection> {
    let fields = rule_fields(playlist).await?;
    let rules = Field::repeater("dynamic_groups_config", "Dynamic Groups Configuration", fields, 12)
        .repeater_items("Add dynamic group", &["name", "type", "source"], "New rule", new_rule())
        .item_label_joined()
        .reorderable()
        .disabled_by("enabled")
        .column_span_full();

    Ok(FormSection::new(
        Some("Dynamic Groups (TMDB)"),
        vec![
            Field::toggle("reclassify_vod_groups_to_tmdb_genres", "Auto-reclassify VOD groups to TMDB genres on sync")
                .info("After each sync, route each enabled VOD channel out of any group that doesn't match a TMDB genre into its own genre group (or \"Uncategorized\" if no genre data). Groups referenced by an Auto-Add to Custom Playlist rule, or merged groups, are never touched."),
            Field::toggle("reclassify_series_categories_to_tmdb_genres", "Auto-reclassify Series categories to TMDB genres on sync")
                .info("After each sync, route each enabled series out of any category that doesn't match a TMDB genre into its own genre category (or \"Uncategorized\" if no genre data). Categories referenced by an Auto-Add to Custom Playlist rule, or merged categories, are never touched. Independent of the VOD toggle, turn this on/off separately if genre-based categorization doesn't fit how you organize series."),
            rules,
        ],
    )
    .description("Per-playlist virtual groups computed from TMDB list endpoints (Trending, Popular, In Theatres, Coming Soon, Top <Genre>, by TV Network, by Streaming Service). Categories are prepended to the Xtream VOD/series category lists. Requires the TMDB API key in Settings → TMDB Integration.")
    .columns(2))
}

/// A new rule's values.
pub(in crate::http::handlers::ui) fn new_rule() -> BTreeMap<String, Value> {
    BTreeMap::from([
        ("enabled".to_owned(), json!(true)),
        ("type".to_owned(), json!("")),
        ("source".to_owned(), json!("")),
        ("genre_id".to_owned(), json!("")),
        ("network_id".to_owned(), json!("")),
        ("provider_id".to_owned(), json!("")),
        ("region".to_owned(), json!("")),
        ("time_window".to_owned(), json!("week")),
        ("pages".to_owned(), json!("3")),
        ("name".to_owned(), json!("")),
        ("cache_enabled".to_owned(), json!(false)),
        ("cache_never_expire".to_owned(), json!(false)),
        ("cache_keep_days".to_owned(), json!(0)),
        ("cache_max_items".to_owned(), json!(20)),
    ])
}

/// A rule's fields (`getDynamicGroupRuleSchema()`), their lookups and preview the playlist's
/// (a new one's, `create`, has no preview).
pub(in crate::http::handlers::ui) async fn rule_fields(playlist: &Playlist) -> laravel::Result<Vec<Field>> {
    let caching = caching_enabled().await?;
    let pages: Vec<Choice> = (1..=MAX_PAGES)
        .map(|pages| {
            let items = pages * 20;
            Choice::new(
                &pages.to_string(),
                &lang::trans(":pages (~:items items)", &[("pages", &pages), ("items", &items)]),
            )
        })
        .collect();
    let lookup = |list: &str| format!("{}/dynamic-groups/{list}", super::record_path(playlist));

    let mut fields = vec![
        Field::toggle("enabled", "Enabled").on().column_span(1),
        Field::select(
            "type",
            "Content Type",
            pairs(choices(&[("vod", "VOD (Movies)"), ("series", "Series")])),
        )
        .column_span(2)
        // A provider, genre or network of the other content type isn't offered any more
        .sets_on_change(
            None,
            &[
                ("source", json!("")),
                ("genre_id", json!("")),
                ("network_id", json!("")),
                ("provider_id", json!("")),
                ("region", json!("")),
                ("time_window", json!("")),
                ("pages", json!("")),
            ],
        ),
        Field::select("source", "Source", pairs(choices(sources("vod"))))
            .options_when("type", "series", choices(sources("series")))
            .column_span(3),
        Field::select("genre_id", "Genre", Vec::<(String, String)>::new())
            .options_from(lookup("genres"), &["type"])
            .visible_when_equals("source", "top_genre")
            .column_span(6),
        Field::select(
            "network_id",
            "TV Network",
            TV_NETWORKS
                .iter()
                .map(|(id, name)| (id.to_string(), (*name).to_owned()))
                .collect::<Vec<_>>(),
        )
        .visible_when_equals("source", "tmdb_network")
        .column_span(6),
        Field::select("provider_id", "Streaming Service", Vec::<(String, String)>::new())
            .options_from(lookup("providers"), &["type", "region"])
            .visible_when_equals("source", "provider")
            .column_span(5),
        Field::text("region", "Region")
            .placeholder("US")
            .visible_when_equals("source", "provider")
            .column_span(1),
        Field::select(
            "time_window",
            "Time Window",
            pairs(choices(&[("day", "Today"), ("week", "This Week")])),
        )
        .visible_when_equals("source", "trending")
        .column_span(6),
        Field::select("pages", "Pages to Fetch", pairs(pages))
            .info("TMDB paginates results ~20 per page. Increase this if items you expect (e.g. a recent theatrical release) aren't showing up - they may simply be on a later page than the default covers. Applies to all paginated sources (Trending, Popular, Now Playing, Upcoming, Top Genre).")
            .column_span(3),
        Field::text("name", "Category Name")
            .placeholder("e.g. Trending Now, Top Comedy, Netflix")
            .column_span(9),
    ];
    // With caching off in Settings nothing is cached, so the options hide behind a locked
    // toggle; the card keeps their stored values, so a save meanwhile doesn't wipe them
    if caching {
        fields.extend([
            Field::toggle("cache_enabled", "Cache group members")
                .info("Automatically download this group's members via Cached Downloads. Series rules cache only each series' latest season.")
                .column_span(3),
            Field::toggle("cache_never_expire", "Never expire")
                .info("Keep everything this rule caches, even after it leaves the group. Kept files show as Manual on Cached Downloads.")
                .visible_when("cache_enabled")
                .column_span(3),
            Field::number("cache_keep_days", "Keep after leaving (days)", Some(0), None)
                .info("How long a cached item is kept after it leaves the group. 0 removes it at the next daily cleanup.")
                .visible_when("cache_enabled")
                .hidden_when_all(&[("cache_never_expire", json!(true))])
                .column_span(3),
            Field::number("cache_max_items", "Top N members", Some(1), None)
                .placeholder("No limit")
                .visible_when("cache_enabled")
                .column_span(3),
        ]);
    } else {
        fields.push(
            Field::toggle("cache_enabled_locked", "Cache group members")
                .help("Caching is currently disabled in Settings.")
                .disabled(true)
                .column_span(3),
        );
    }

    // Matching runs against the playlist's synced rows, so there's nothing to preview before
    // it's saved
    if playlist.id != 0 {
        fields.push(
            Field::preview(
                "dynamic_group_preview",
                "Preview",
                lookup("preview"),
                &[
                    "name",
                    "type",
                    "source",
                    "genre_id",
                    "network_id",
                    "provider_id",
                    "region",
                    "time_window",
                    "pages",
                ],
                "Preview the entries this rule currently matches",
            )
            .column_span_full(),
        );
    }

    Ok(fields)
}

/// The rules as stored (a list, or the panel's UUID-keyed object).
pub(in crate::http::handlers::ui) fn stored_rules(playlist: &Playlist) -> Vec<Map<String, Value>> {
    let rules: Vec<Value> = match playlist.dynamic_groups_config.clone() {
        Some(Value::Array(rules)) => rules,
        Some(Value::Object(rules)) => rules.into_iter().map(|(_, rule)| rule).collect(),
        _ => Vec::new(),
    };
    rules
        .into_iter()
        .filter_map(|rule| match rule {
            Value::Object(rule) => Some(rule),
            _ => None,
        })
        .collect()
}

/// The section's values: the toggles, and each rule with its `tmdb_params` as fields of its
/// card (ids as text). Its cache options stay in the card as stored.
pub(super) fn values(playlist: &Playlist) -> Vec<(String, Value)> {
    let rules: Vec<Value> = stored_rules(playlist)
        .into_iter()
        .map(|rule| Value::Object(card(&rule)))
        .collect();
    vec![
        (
            "reclassify_vod_groups_to_tmdb_genres".to_owned(),
            json!(playlist.reclassify_vod_groups_to_tmdb_genres),
        ),
        (
            "reclassify_series_categories_to_tmdb_genres".to_owned(),
            json!(playlist.reclassify_series_categories_to_tmdb_genres),
        ),
        ("dynamic_groups_config".to_owned(), json!(rules)),
    ]
}

/// A stored rule as its card's values: its `tmdb_params` as fields (ids as text), its cache
/// options as stored.
pub(in crate::http::handlers::ui) fn card(rule: &Map<String, Value>) -> Map<String, Value> {
    let params = rule.get("tmdb_params").cloned().unwrap_or(Value::Null);
    let text = |value: Option<&Value>, default: &str| {
        value
            .filter(|value| !value.is_null())
            .map_or_else(|| default.to_owned(), php_json::to_string)
    };
    let param = |name: &str, default: &str| text(params.get(name), default);
    let mut card = rule.clone();
    card.remove("tmdb_params");
    for (name, value) in [
        ("enabled", json!(rule.get("enabled").is_none_or(php_json::truthy))),
        ("type", json!(text(rule.get("type"), ""))),
        ("source", json!(text(rule.get("source"), ""))),
        ("name", json!(text(rule.get("name"), ""))),
        ("genre_id", json!(param("genre_id", ""))),
        ("network_id", json!(param("network_id", ""))),
        ("provider_id", json!(param("provider_id", ""))),
        ("region", json!(param("region", ""))),
        ("time_window", json!(param("time_window", "week"))),
        ("pages", json!(param("pages", "3"))),
    ] {
        card.insert(name.to_owned(), value);
    }
    // The number fields edit numbers
    for name in ["cache_keep_days", "cache_max_items"] {
        if let Some(number) = rule.get(name).filter(|value| !value.is_null()) {
            card.insert(name.to_owned(), json!(php_json::int(number)));
        }
    }
    card
}

/// A dynamic group rule (a Processing tab card, or the Dynamic Groups listings' form).
#[laravel::input]
#[validate(authenticated)]
pub struct DynamicGroupRule {
    enabled: Option<bool>,
    #[validate(required, one_of(["vod", "series"]), label = "Content Type")]
    r#type: Option<String>,
    #[validate(required, label = "Source")]
    source: Option<String>,
    #[validate(required_if(source, "top_genre").message("The :attribute field is required."), label = "Genre")]
    genre_id: Option<String>,
    #[validate(required_if(source, "tmdb_network").message("The :attribute field is required."), label = "TV Network")]
    network_id: Option<String>,
    #[validate(required_if(source, "provider").message("The :attribute field is required."), label = "Streaming Service")]
    provider_id: Option<String>,
    #[validate(max_length(2), label = "Region")]
    region: Option<String>,
    #[validate(one_of(["day", "week"]), label = "Time Window")]
    time_window: Option<String>,
    #[validate(one_of(["1", "2", "3", "4", "5", "6", "7", "8", "9", "10"]), label = "Pages to Fetch")]
    pages: Option<String>,
    #[validate(required, label = "Category Name")]
    name: Option<String>,
    cache_enabled: Option<bool>,
    cache_never_expire: Option<bool>,
    #[validate(min_value(0), label = "Keep after leaving (days)")]
    cache_keep_days: Option<i64>,
    #[validate(min_value(1), label = "Top N members")]
    cache_max_items: Option<i64>,
    /// The Dynamic Groups listings' form picks the playlist the rule goes into.
    playlist_id: Option<String>,
}

fn filled(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|value| !value.is_empty())
}

impl DynamicGroupRule {
    /// The playlist picked on the Dynamic Groups listings' form.
    pub(in crate::http::handlers::ui) fn playlist_id(&self) -> Option<i64> {
        filled(&self.playlist_id).and_then(|id| id.parse().ok())
    }

    /// The rule as a listing's type (its Content Type isn't offered there).
    pub(in crate::http::handlers::ui) fn of_type(mut self, kind: &str) -> Self {
        self.r#type = Some(kind.to_owned());
        self
    }

    fn kind(&self) -> &str {
        self.r#type.as_deref().unwrap_or_default()
    }

    fn source(&self) -> &str {
        self.source.as_deref().unwrap_or_default()
    }
}

/// Each rule's source is one of its content type's, the source's own option is picked, and no
/// two rules share a content type, source and category name (they'd fill the same group).
pub(super) fn check(rules: &[DynamicGroupRule]) -> laravel::Result<()> {
    check_at(rules, |index, field| format!("dynamic_groups_config.{index}.{field}"))
}

/// `check()`, its errors at `path(index, field)`.
pub(in crate::http::handlers::ui) fn check_at(
    rules: &[DynamicGroupRule],
    path: impl Fn(usize, &str) -> String,
) -> laravel::Result<()> {
    let required = |label: &str| {
        lang::trans(
            "The :attribute field is required.",
            &[("attribute", &lang::trans(label, &[]))],
        )
    };
    let mut errors = InvalidInput::new();
    for (index, rule) in rules.iter().enumerate() {
        let path = |field: &str| path(index, field);
        if !sources(rule.kind()).iter().any(|(source, _)| *source == rule.source()) {
            errors.add(
                path("source"),
                lang::trans(
                    "The selected :attribute is invalid.",
                    &[("attribute", &lang::trans("Source", &[]))],
                ),
            );
        }
        let needs = match rule.source() {
            "top_genre" => Some(("genre_id", &rule.genre_id, "Genre")),
            "tmdb_network" => Some(("network_id", &rule.network_id, "TV Network")),
            "provider" => Some(("provider_id", &rule.provider_id, "Streaming Service")),
            _ => None,
        };
        // An id the picker didn't offer (its rules require one, an empty one)
        if let Some((field, value, label)) = needs
            && filled(value).is_some_and(|id| id.parse::<i64>().is_err())
        {
            errors.add(path(field), required(label));
        }
        let Some(name) = filled(&rule.name) else {
            continue;
        };
        let same = rules
            .iter()
            .filter(|other| other.kind() == rule.kind() && other.source() == rule.source())
            .filter(|other| filled(&other.name) == Some(name))
            .count();
        if !rule.kind().is_empty() && !rule.source().is_empty() && same > 1 {
            errors.add(
                path("name"),
                lang::trans(
                    "Another dynamic group rule already uses this content type, source and category name.",
                    &[],
                ),
            );
        }
    }
    if !errors.is_empty() {
        return Err(errors.into());
    }
    Ok(())
}

/// The rules as stored, in order: `tmdb_params` holds the fields its source shows, and the
/// cache options are saved while caching is on and the rule caches (with caching off, as the
/// card kept them).
pub(in crate::http::handlers::ui) async fn stored(rules: &[DynamicGroupRule]) -> laravel::Result<Value> {
    let caching = caching_enabled().await?;
    Ok(rules
        .iter()
        .map(|rule| {
            let params = tmdb_params(rule);
            let mut stored = json!({
                "enabled": rule.enabled.unwrap_or(true),
                "type": rule.r#type,
                "source": rule.source,
                "tmdb_params": params,
                "name": rule.name,
            });
            let caches = rule.cache_enabled.unwrap_or(false);
            if caching || rule.cache_enabled.is_some() {
                stored["cache_enabled"] = json!(caches);
            }
            if caches {
                stored["cache_never_expire"] = json!(rule.cache_never_expire.unwrap_or(false));
                stored["cache_keep_days"] = json!(rule.cache_keep_days.unwrap_or(0));
                stored["cache_max_items"] = json!(rule.cache_max_items);
            }
            stored
        })
        .collect())
}

/// A rule's `tmdb_params`: its source's own options and the pages to fetch.
fn tmdb_params(rule: &DynamicGroupRule) -> Map<String, Value> {
    let id = |value: &Option<String>| filled(value).and_then(|id| id.parse::<i64>().ok());
    let mut params = Map::new();
    match rule.source() {
        "top_genre" => {
            params.insert("genre_id".into(), json!(id(&rule.genre_id)));
        }
        "tmdb_network" => {
            params.insert("network_id".into(), json!(id(&rule.network_id)));
        }
        "provider" => {
            params.insert("provider_id".into(), json!(id(&rule.provider_id)));
            params.insert("region".into(), json!(filled(&rule.region)));
        }
        "trending" => {
            params.insert("time_window".into(), json!(filled(&rule.time_window)));
        }
        _ => {}
    }
    params.insert(
        "pages".into(),
        json!(filled(&rule.pages).and_then(|pages| pages.parse::<i64>().ok())),
    );
    params
}

/// What the genre and streaming service lookups are sent: the rule's content type, and the
/// region its services are for.
#[laravel::query]
pub struct TmdbLookup {
    r#type: Option<String>,
    region: Option<String>,
}

fn tmdb_kind(lookup: &TmdbLookup) -> &'static str {
    if lookup.r#type.as_deref() == Some("series") {
        "tv"
    } else {
        "movie"
    }
}

/// The Genre select's options: TMDB's movie or TV genres (none without a TMDB key).
pub async fn genres(
    user: laravel::auth::Authenticated<crate::models::User>,
    Params(record): Params<String>,
    Query(lookup): Query<TmdbLookup>,
) -> laravel::Result<Json<Vec<Choice>>> {
    super::find_or_new(&user, &record).await?;
    let settings = GeneralSettings::load().await?;
    let Some(tmdb) = crate::media::on_demand::tmdb_config(&settings) else {
        return Ok(Json(Vec::new()));
    };
    let genres = crate::media::tmdb::client::Client::new(tmdb)
        .genres(tmdb_kind(&lookup))
        .await;
    Ok(Json(
        genres
            .into_iter()
            .map(|(id, name)| Choice::new(&id.to_string(), &name))
            .collect(),
    ))
}

/// The Streaming Service select's options: the region's services (US without one).
pub async fn providers(
    user: laravel::auth::Authenticated<crate::models::User>,
    Params(record): Params<String>,
    Query(lookup): Query<TmdbLookup>,
) -> laravel::Result<Json<Vec<Choice>>> {
    super::find_or_new(&user, &record).await?;
    let settings = GeneralSettings::load().await?;
    let Some(tmdb) = crate::media::on_demand::tmdb_config(&settings) else {
        return Ok(Json(Vec::new()));
    };
    let region = lookup
        .region
        .as_deref()
        .map(str::trim)
        .filter(|region| !region.is_empty())
        .unwrap_or("US");
    let providers = crate::media::tmdb::client::Client::new(tmdb)
        .watch_providers(tmdb_kind(&lookup), region)
        .await;
    Ok(Json(
        providers
            .into_iter()
            .map(|(id, name)| Choice::new(&id.to_string(), &name))
            .collect(),
    ))
}

/// The rule a card's Preview is sent: the card as it's edited, before anything is saved.
#[laravel::query]
pub struct RulePreview {
    name: Option<String>,
    r#type: Option<String>,
    source: Option<String>,
    genre_id: Option<String>,
    network_id: Option<String>,
    provider_id: Option<String>,
    region: Option<String>,
    time_window: Option<String>,
    pages: Option<String>,
}

/// A rule card's "Preview" (`getDynamicGroupPreviewData()`): the playlist's entries the rule
/// matches now, and TMDB's titles it doesn't have, as a sync would attach them (the same
/// TMDB collection and `itemsMatchingTmdbIds()`).
pub async fn preview(
    user: laravel::auth::Authenticated<crate::models::User>,
    Params(record): Params<String>,
    Query(query): Query<RulePreview>,
) -> laravel::Result<Json<PreviewPanel>> {
    let playlist = super::find_or_new(&user, &record).await?;
    let name = query.name.as_deref().map(str::trim).unwrap_or_default();
    let heading = if name.is_empty() {
        lang::trans("Preview dynamic group", &[])
    } else {
        lang::trans("Preview: :name", &[("name", &name)])
    };
    let notice = |message: &str| {
        Ok(Json(PreviewPanel {
            heading: heading.clone(),
            notice: Some(lang::trans(message, &[])),
            ..PreviewPanel::default()
        }))
    };
    if playlist.id == 0 {
        return notice("Save the source before previewing dynamic groups.");
    }
    let rule = DynamicGroupRule {
        enabled: None,
        r#type: query.r#type,
        source: query.source,
        genre_id: query.genre_id,
        network_id: query.network_id,
        provider_id: query.provider_id,
        region: query.region,
        time_window: query.time_window,
        pages: query.pages,
        name: None,
        cache_enabled: None,
        cache_never_expire: None,
        cache_keep_days: None,
        cache_max_items: None,
        playlist_id: None,
    };
    let kind = rule.kind().to_owned();
    if !["vod", "series"].contains(&kind.as_str()) || rule.source().is_empty() {
        return notice("Select a content type and source first.");
    }
    let settings = GeneralSettings::load().await?;
    let Some(tmdb) = crate::media::on_demand::tmdb_config(&settings) else {
        return notice("TMDB is not configured. Add your TMDB API key in Settings → TMDB Integration.");
    };
    let results = crate::media::tmdb::client::Client::new(tmdb)
        .dynamic_group_results(&kind, rule.source(), &Value::Object(tmdb_params(&rule)))
        .await;
    if results.is_empty() {
        return notice("TMDB returned no titles for this rule. Check the rule parameters, or try again later.");
    }
    let tmdb_ids: Vec<String> = results.iter().map(|found| found.id.to_string()).collect();

    // `itemsMatchingTmdbIds()`: bounded by the TMDB ids (a few hundred at most), each with the
    // name shown (a VOD channel's custom one first)
    let items: Vec<(Option<String>, Option<String>)> = if kind == "vod" {
        db::table("channels")
            .select(["tmdb_id", "name", "name_custom"])
            .filter(col("playlist_id").eq(playlist.id) & col("is_vod").eq(true))
            .filter(col("tmdb_id").is_in(tmdb_ids))
            .get::<(Option<String>, Option<String>, Option<String>)>()
            .await?
            .into_iter()
            .map(|(tmdb_id, name, name_custom)| (tmdb_id, name_custom.or(name)))
            .collect()
    } else {
        db::table("series")
            .select(["tmdb_id", "name"])
            .filter(col("playlist_id").eq(playlist.id))
            .filter(col("tmdb_id").is_in(tmdb_ids))
            .get()
            .await?
    };
    let matched_ids: std::collections::HashSet<String> =
        items.iter().filter_map(|(tmdb_id, _)| tmdb_id.clone()).collect();
    let mut matched: Vec<String> = items.into_iter().map(|(_, name)| name.unwrap_or_default()).collect();
    // SORT_NATURAL | SORT_FLAG_CASE
    matched.sort_by(|a, b| natural(&a.to_lowercase(), &b.to_lowercase()));
    let unmatched: Vec<String> = results
        .iter()
        .filter(|found| !matched_ids.contains(&found.id.to_string()))
        .map(|found| match &found.year {
            Some(year) => format!("{} ({year})", found.title),
            None => found.title.clone(),
        })
        .collect();

    let shown = 50;
    let more = |total: usize| {
        (total > shown).then(|| lang::trans("and :count more…", &[("count", &(total - shown).to_string())]))
    };
    let mut lists = Vec::new();
    let mut notice = None;
    if matched.is_empty() {
        notice = Some(lang::trans(
            if kind == "series" {
                "Entries match by TMDB ID. If your series are missing TMDB IDs, run a source sync with TMDB matching enabled first."
            } else {
                "Entries match by TMDB ID. If your VOD channels are missing TMDB IDs, run a source sync with TMDB matching enabled first."
            },
            &[],
        ));
    } else {
        lists.push(PreviewList {
            title: lang::trans("In this playlist", &[]),
            count: None,
            more: more(matched.len()),
            items: matched.iter().take(shown).cloned().collect(),
            checked: true,
        });
    }
    if !unmatched.is_empty() {
        lists.push(PreviewList {
            title: lang::trans("Not in this playlist", &[]),
            count: Some(unmatched.len()),
            more: more(unmatched.len()),
            items: unmatched.into_iter().take(shown).collect(),
            checked: false,
        });
    }
    Ok(Json(PreviewPanel {
        cards: Vec::new(),
        heading,
        notice,
        badge: Some(PreviewBadge {
            label: lang::choice(
                ":count entry matched|:count entries matched",
                matched.len() as i64,
                &[("count", &matched.len().to_string())],
            ),
            tone: if matched.is_empty() {
                Tone::Warning
            } else {
                Tone::Success
            },
        }),
        summary: Some(lang::trans(
            ":total titles returned by TMDB for this rule.",
            &[("total", &results.len().to_string())],
        )),
        lists,
    }))
}
