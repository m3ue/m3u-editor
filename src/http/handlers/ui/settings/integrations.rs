//! Settings > Integrations (`ManageIntegrationSettings`): TMDB, AIOStreams, MediaFlow Proxy and
//! the Sports APIs, a tab each, with their connection tests.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::http::client;
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::{Value, json};

use super::{Changes, SettingsPage, admin, hidden_pages, stored};
use crate::http::handlers::ui::resource::{
    Choice, Field, FieldAction, Form, FormSection, FormTab, Icon, Method, RegexTester, Tone, toast,
};
use crate::models::User;
use crate::sports::Sports;
use crate::sports::espn::{DEFAULT_API_URL, Espn};
use crate::sports::thesportsdb::{FREE_KEY, TheSportsDb};
use crate::support::settings::GeneralSettings;

/// The TMDB search languages.
const TMDB_LANGUAGES: [(&str, &str); 22] = [
    ("en-US", "English (US)"),
    ("en-GB", "English (UK)"),
    ("de-DE", "German"),
    ("fr-FR", "French"),
    ("es-ES", "Spanish (Spain)"),
    ("es-MX", "Spanish (Mexico)"),
    ("it-IT", "Italian"),
    ("pt-PT", "Portuguese"),
    ("pt-BR", "Portuguese (Brazil)"),
    ("nl-NL", "Dutch"),
    ("pl-PL", "Polish"),
    ("ru-RU", "Russian"),
    ("ja-JP", "Japanese"),
    ("ko-KR", "Korean"),
    ("zh-CN", "Chinese (Simplified)"),
    ("zh-TW", "Chinese (Traditional)"),
    ("ar-SA", "Arabic"),
    ("tr-TR", "Turkish"),
    ("sv-SE", "Swedish"),
    ("da-DK", "Danish"),
    ("fi-FI", "Finnish"),
    ("no-NO", "Norwegian"),
];

/// The page's settings and their class defaults.
fn defaults() -> Vec<(&'static str, Value)> {
    vec![
        ("tmdb_api_key", Value::Null),
        ("tmdb_language", json!("en-US")),
        ("tmdb_auto_lookup_on_import", json!(false)),
        ("tmdb_auto_create_groups", json!(false)),
        ("tmdb_auto_enrich_on_fetch", json!(false)),
        ("tmdb_auto_lookup_all_new", json!("enabled")),
        ("tmdb_rate_limit", json!(40)),
        ("tmdb_confidence_threshold", json!(80)),
        ("tmdb_min_vote_count", json!(25)),
        ("vod_stream_file_sync_name_filter_enabled", json!(false)),
        ("vod_stream_file_sync_name_filter_patterns", json!([])),
        ("stream_file_sync_name_filter_enabled", json!(false)),
        ("stream_file_sync_name_filter_patterns", json!([])),
        ("aiostreams_rate_limit", json!(20)),
        ("aiostreams_max_failover_candidates", json!(3)),
        ("mediaflow_proxy_url", Value::Null),
        ("mediaflow_proxy_port", Value::Null),
        ("mediaflow_proxy_password", Value::Null),
        ("mediaflow_proxy_playlist_user_agent", json!(false)),
        ("mediaflow_proxy_user_agent", Value::Null),
        ("mediaflow_proxy_rewrite_stream_urls", json!(false)),
        ("sports_espn_enabled", json!(false)),
        ("sports_espn_api_url", Value::Null),
        ("sports_tsdb_enabled", json!(false)),
        ("sports_tsdb_api_key", Value::Null),
        ("sports_league_ids", json!([])),
    ]
}

fn tmdb_tab() -> FormTab {
    let prefix_patterns = |name: &str, label: &str, help: &str, toggle: &str, samples: &str| {
        Field::tags(name, label, &[])
            .placeholder("EN - ")
            .help(help)
            .regex_tester(RegexTester::new("u", samples))
            .visible_when(toggle)
    };
    FormTab::new(
        "tmdb",
        "TMDB",
        vec![
            FormSection::new(
                Some("TMDB Integration"),
                vec![
                    Field::password("tmdb_api_key", "TMDB API Key")
                        .placeholder("Enter your TMDB API Key (v3 auth)")
                        .help("Your TMDB API key (v3 auth). You can get one for free at themoviedb.org."),
                    Field::select(
                        "tmdb_language",
                        "Search Language",
                        TMDB_LANGUAGES.map(|(value, label)| (value.to_owned(), label.to_owned())),
                    )
                    .help("Preferred language for TMDB searches."),
                    Field::buttons_row(
                        "tmdb_actions",
                        vec![
                            FieldAction::new("test_tmdb_connection", "Test connection", "/settings/integrations/test-tmdb")
                                .icon(Icon::Signal)
                                .sends(&["tmdb_api_key"]),
                            FieldAction::link(
                                "get_tmdb_api_key",
                                "Get API Key",
                                "https://www.themoviedb.org/settings/api",
                                true,
                            )
                            .icon(Icon::ExternalLink),
                        ],
                    )
                    .column_span_full(),
                    Field::toggle("tmdb_auto_lookup_on_import", "Auto-lookup on metadata fetch")
                        .help("Look up TMDB IDs when fetching metadata. May slow imports for large sources."),
                    Field::toggle("tmdb_auto_create_groups", "Auto-create groups/categories from TMDB genres")
                        .help("Create groups (VOD) and categories (Series) from TMDB genres. When off, only existing ones are used."),
                    Field::toggle("tmdb_auto_enrich_on_fetch", "Auto-enrichment on request")
                        .help("Fetch TMDB data (cast, artwork, plot) the first time a title is opened in a client, instead of during sync.")
                        .column_span_full(),
                    Field::buttons(
                        "tmdb_auto_lookup_all_new",
                        "Auto-lookup scope",
                        vec![
                            Choice::new("enabled", "Only enabled").icon(Icon::Check),
                            Choice::new("new", "All new").icon(Icon::Plus),
                            Choice::new("both", "Both").icon(Icon::SquarePlus),
                        ],
                    )
                    .help("Whether to automatically lookup TMDB IDs for all new VOD and Series, or only those that are enabled (default), or both.")
                    .column_span_full()
                    .visible_when("tmdb_auto_lookup_on_import"),
                    Field::number("tmdb_rate_limit", "Rate Limit (requests/second)", Some(1), Some(50))
                        .placeholder("40")
                        .help("Maximum TMDB API requests per second. TMDB allows ~40 req/s for free accounts."),
                    Field::number(
                        "tmdb_confidence_threshold",
                        "Match Confidence Threshold (%)",
                        Some(50),
                        Some(100),
                    )
                    .placeholder("80")
                    .help("Minimum title similarity percentage (50-100) required to accept a match. Higher values = stricter matching."),
                    Field::number("tmdb_min_vote_count", "Minimum Vote Count", Some(0), Some(10000))
                        .placeholder("25")
                        .help("Ratings with fewer TMDB votes than this are hidden.")
                        .column_span_full(),
                ],
            )
            .description("Look up TMDB, TVDB and IMDB IDs for your VOD and Series.")
            .columns(2),
            FormSection::new(
                Some("Title Cleaning for TMDB Lookup"),
                vec![
                    Field::toggle(
                        "vod_stream_file_sync_name_filter_enabled",
                        "Strip provider prefixes from VOD titles before matching",
                    )
                    .help("Remove prefix patterns from VOD titles before searching TMDB."),
                    prefix_patterns(
                        "vod_stream_file_sync_name_filter_patterns",
                        "VOD title prefix patterns",
                        "Strings to strip from VOD titles before TMDB lookup. Press [tab] or [return] to add each pattern.",
                        "vod_stream_file_sync_name_filter_enabled",
                        "vod_channels",
                    ),
                    Field::toggle(
                        "stream_file_sync_name_filter_enabled",
                        "Strip provider prefixes from Series titles before matching",
                    )
                    .help("Remove prefix patterns from Series titles before searching TMDB.")
                    .column_span(1),
                    prefix_patterns(
                        "stream_file_sync_name_filter_patterns",
                        "Series title prefix patterns",
                        "Strings to strip from Series titles before TMDB lookup. Press [tab] or [return] to add each pattern.",
                        "stream_file_sync_name_filter_enabled",
                        "series",
                    ),
                ],
            )
            .description("Strip provider prefixes like \"EN - \" or \"4K-EN - \" from titles before matching with TMDB.")
            .columns(2),
        ],
    )
    .icon(Icon::Film)
}

fn aiostreams_tab() -> FormTab {
    FormTab::new(
        "aiostreams",
        "AIOStreams",
        vec![
            FormSection::new(
                Some("AIOStreams Integration"),
                vec![
                    Field::number("aiostreams_rate_limit", "Rate Limit (requests/minute)", Some(1), Some(120))
                        .placeholder("20")
                        .info("Applies to every request m3u-editor makes to an AIOStreams instance (manifest, catalog, stream, and meta lookups combined), per integration. Keep this low if you use a shared/hosted AIOStreams instance you don't control the server-side rate limits for - AIOStreams' own defaults for the addon endpoints it exposes range from ~40 to ~360 requests/minute depending on endpoint, so the default here is still well below the strictest of those.")
                        .help("Maximum combined AIOStreams requests per minute, per integration. Lower is safer for hosted/shared instances."),
                    Field::number(
                        "aiostreams_max_failover_candidates",
                        "Max Failover Candidates",
                        Some(1),
                        Some(10),
                    )
                    .placeholder("3")
                    .help("Ranked streams to keep per title (1 primary plus failovers). Higher values survive more dead links but fetch more streams."),
                ],
            )
            .description("Tune how aggressively m3u-editor calls your AIOStreams addon instance(s) when browsing catalogs and resolving streams.")
            .columns(2),
        ],
    )
    .icon(Icon::Signal)
}

fn mediaflow_tab() -> FormTab {
    FormTab::new(
        "mediaflow",
        "MediaFlow Proxy",
        vec![
            FormSection::new(
                Some("MediaFlow Proxy"),
                vec![
                    Field::text("mediaflow_proxy_url", "Proxy URL").placeholder("http://your-mediaflow-host:8888"),
                    Field::number("mediaflow_proxy_port", "Proxy Port (Alternative)", None, None)
                        .help("Alternative port if not specified in the URL."),
                    Field::password("mediaflow_proxy_password", "API Password")
                        .help("The API_PASSWORD configured on your MediaFlow Proxy instance."),
                    Field::toggle(
                        "mediaflow_proxy_playlist_user_agent",
                        "Use Proxy User Agent for Playlists (M3U8/MPD)",
                    )
                    .help("If enabled, the User Agent will also be used for fetching playlist files. Otherwise, the default User Agent is used for playlists."),
                    Field::text("mediaflow_proxy_user_agent", "Proxy User Agent for Media Streams")
                        .placeholder("VLC/3.0.21 LibVLC/3.0.21")
                        .column_span(2),
                    Field::toggle("mediaflow_proxy_rewrite_stream_urls", "Automatically Rewrite Stream URLs")
                        .help("Route stream URLs in playlists and Xtream API responses through MediaFlow Proxy, unless m3u-proxy already handles them.")
                        .column_span_full(),
                    Field::buttons_row(
                        "mediaflow_actions",
                        vec![
                            FieldAction::new(
                                "test_mediaflow_connection",
                                "Test Connection",
                                "/settings/integrations/test-mediaflow",
                            )
                            .icon(Icon::Signal)
                            .sends(&["mediaflow_proxy_url", "mediaflow_proxy_port", "mediaflow_proxy_password"]),
                            FieldAction::link(
                                "mfproxy_docs",
                                "Docs",
                                "https://mhdzumair.github.io/mediaflow-proxy/",
                                true,
                            )
                            .icon(Icon::ExternalLink),
                            FieldAction::link(
                                "mfproxy_git",
                                "GitHub",
                                "https://github.com/mhdzumair/mediaflow-proxy",
                                true,
                            )
                            .icon(Icon::ExternalLink),
                        ],
                    )
                    .column_span_full(),
                ],
            )
            .description("Route playlists, EPG and the Xtream API through MediaFlow Proxy. Proxied URLs appear on each playlist's detail page.")
            .columns(3),
        ],
    )
    .icon(Icon::ShieldCheck)
}

fn sports_tab(settings: &GeneralSettings) -> FormTab {
    // Neither provider on: Filament's `visible(espn || tsdb)`
    let neither = [
        ("sports_espn_enabled", json!(false)),
        ("sports_tsdb_enabled", json!(false)),
    ];
    let selected: Vec<String> = crate::playlist::output::items(settings.value("sports_league_ids"))
        .iter()
        .map(crate::support::json::to_string)
        .collect();
    let leagues = Sports::league_scope_options(
        settings.bool("sports_espn_enabled", false),
        settings.bool("sports_tsdb_enabled", false),
        &selected,
    )
    .into_iter()
    .flat_map(|(sport, leagues)| {
        leagues
            .into_iter()
            .map(move |(id, name)| Choice::new(&id, &format!("{sport}: {name}")))
    })
    .collect();

    FormTab::new(
        "sports",
        "Sports API",
        vec![
            FormSection::new(
                None,
                vec![
                    Field::callout(
                        "aed_callout",
                        Some("Generate EPG data for your channels"),
                        "Create an AED profile, turn on \"Match real games\", and assign it to your channels or groups.",
                        Tone::Info,
                    )
                    .hidden_when_all(&neither),
                    Field::buttons_row(
                        "aed_actions",
                        vec![FieldAction::link("open_aed_profiles", "Open AED Profiles", "/aed-profiles", false).icon(Icon::ArrowUpRight)],
                    )
                    .hidden_when_all(&neither),
                ],
            ),
            FormSection::new(
                Some("Sports API (ESPN)"),
                vec![
                    Field::callout(
                        "espn_callout",
                        Some("Unofficial API"),
                        "ESPN's public API is undocumented and may change without notice. M3U Editor caches the data, so TV apps never contact ESPN directly.",
                        Tone::Warning,
                    ),
                    Field::toggle("sports_espn_enabled", "Use ESPN API (Unofficial)")
                        .help("Shows the Sports screen in M3U TV. Channels are matched using your EPG and channel names, so games are only watchable when your playlist carries them.")
                        .column_span_full(),
                    Field::text("sports_espn_api_url", "API URL")
                        .placeholder(DEFAULT_API_URL)
                        .help("Optional. Leave empty to use ESPN's own. Scoreboards are read from {base}/{sport}/{league}/scoreboard.")
                        .column_span_full()
                        .visible_when("sports_espn_enabled"),
                    Field::buttons_row(
                        "espn_actions",
                        vec![
                            FieldAction::new("test_sports_connection", "Test Connection", "/settings/integrations/test-espn")
                                .icon(Icon::Signal)
                                .sends(&["sports_espn_api_url"]),
                        ],
                    )
                    .column_span_full(),
                ],
            )
            .columns(2),
            FormSection::new(
                Some("Sports API (TheSportsDB)"),
                vec![
                    Field::callout(
                        "tsdb_callout",
                        Some("Paid API key required"),
                        "Adds hundreds of leagues ESPN does not carry, or replaces ESPN entirely. The free key (123) is too limited and is not accepted. Data provided by TheSportsDB.",
                        Tone::Info,
                    ),
                    Field::toggle("sports_tsdb_enabled", "Use TheSportsDB")
                        .help("With ESPN also on, a league both carry comes from ESPN, so games never appear twice.")
                        .column_span_full(),
                    Field::password("sports_tsdb_api_key", "TheSportsDB API Key")
                        .column_span_full()
                        .visible_when("sports_tsdb_enabled"),
                    Field::buttons_row(
                        "tsdb_actions",
                        vec![
                            FieldAction::new("test_tsdb_connection", "Test Connection", "/settings/integrations/test-tsdb")
                                .icon(Icon::Signal)
                                .sends(&["sports_tsdb_api_key"]),
                            FieldAction::link("get_tsdb_api_key", "Get API Key", "https://www.thesportsdb.com/pricing", true)
                                .icon(Icon::ExternalLink),
                        ],
                    )
                    .column_span_full(),
                ],
            )
            .columns(2),
            FormSection::new(
                Some("Leagues"),
                vec![
                    Field::multi_select("sports_league_ids", "Limit to Leagues", leagues)
                        .placeholder("All leagues")
                        .note("Recommended")
                        .help("Only these leagues are fetched and offered in M3U TV and AED profiles. Leave empty to use every league."),
                ],
            )
            .hidden_when_all(&neither),
        ],
    )
    .icon(Icon::Trophy)
}

pub async fn show(user: Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    admin(&user)?;
    let settings = GeneralSettings::load().await?;

    let mut values = BTreeMap::new();
    for (name, default) in defaults() {
        values.insert(name.to_owned(), stored(&settings, name, default));
    }
    // A null list edits as an empty one
    for name in [
        "vod_stream_file_sync_name_filter_patterns",
        "stream_file_sync_name_filter_patterns",
        "sports_league_ids",
    ] {
        if values.get(name).is_some_and(Value::is_null) {
            values.insert(name.to_owned(), json!([]));
        }
    }

    let form = Form {
        url: "/settings/integrations".into(),
        method: Method::Put,
        tabs: vec![tmdb_tab(), aiostreams_tab(), mediaflow_tab(), sports_tab(&settings)],
        values,
        submit_label: "Save changes".into(),
    };

    Ok(SettingsPage {
        title: "Integrations".into(),
        page: "integrations".into(),
        form,
        header_actions: Vec::new(),
        hidden_pages: hidden_pages(),
    }
    .render())
}

/// The page's fields, each sent unless it's hidden.
#[laravel::input]
#[validate(anyone)]
pub struct IntegrationsForm {
    tmdb_api_key: Sometimes<Option<String>>,
    tmdb_language: Sometimes<Option<String>>,
    tmdb_auto_lookup_on_import: Sometimes<bool>,
    tmdb_auto_create_groups: Sometimes<bool>,
    tmdb_auto_enrich_on_fetch: Sometimes<bool>,
    #[validate(one_of(["enabled", "new", "both"]), label = "Auto-lookup scope")]
    tmdb_auto_lookup_all_new: Sometimes<Option<String>>,
    #[validate(min_value(1), max_value(50), label = "Rate Limit (requests/second)")]
    tmdb_rate_limit: Sometimes<Option<i64>>,
    #[validate(min_value(50), max_value(100), label = "Match Confidence Threshold (%)")]
    tmdb_confidence_threshold: Sometimes<Option<i64>>,
    #[validate(min_value(0), max_value(10000), label = "Minimum Vote Count")]
    tmdb_min_vote_count: Sometimes<Option<i64>>,
    vod_stream_file_sync_name_filter_enabled: Sometimes<bool>,
    vod_stream_file_sync_name_filter_patterns: Sometimes<Vec<String>>,
    stream_file_sync_name_filter_enabled: Sometimes<bool>,
    stream_file_sync_name_filter_patterns: Sometimes<Vec<String>>,
    #[validate(min_value(1), max_value(120), label = "Rate Limit (requests/minute)")]
    aiostreams_rate_limit: Sometimes<Option<i64>>,
    #[validate(min_value(1), max_value(10), label = "Max Failover Candidates")]
    aiostreams_max_failover_candidates: Sometimes<Option<i64>>,
    mediaflow_proxy_url: Sometimes<Option<String>>,
    mediaflow_proxy_port: Sometimes<Option<f64>>,
    mediaflow_proxy_password: Sometimes<Option<String>>,
    mediaflow_proxy_playlist_user_agent: Sometimes<bool>,
    mediaflow_proxy_user_agent: Sometimes<Option<String>>,
    mediaflow_proxy_rewrite_stream_urls: Sometimes<bool>,
    sports_espn_enabled: Sometimes<bool>,
    #[validate(url, label = "API URL")]
    sports_espn_api_url: Sometimes<Option<String>>,
    sports_tsdb_enabled: Sometimes<bool>,
    #[validate(required_if(sports_tsdb_enabled, true), label = "TheSportsDB API Key")]
    sports_tsdb_api_key: Sometimes<Option<String>>,
    sports_league_ids: Sometimes<Vec<String>>,
}

pub async fn update(user: Authenticated<User>, Valid(input): Valid<IntegrationsForm>) -> laravel::Result<Redirect> {
    admin(&user)?;
    if let Sometimes::Present(Some(key)) = &input.sports_tsdb_api_key
        && key == FREE_KEY
    {
        laravel::validation::invalid!(sports_tsdb_api_key => crate::support::lang::trans(
            "The free key is not accepted. A paid TheSportsDB API key is required.",
            &[],
        ));
    }

    let mut changes = Changes::default();
    changes.put("tmdb_api_key", &input.tmdb_api_key);
    changes.put("tmdb_language", &input.tmdb_language);
    changes.put("tmdb_auto_lookup_on_import", &input.tmdb_auto_lookup_on_import);
    changes.put("tmdb_auto_create_groups", &input.tmdb_auto_create_groups);
    changes.put("tmdb_auto_enrich_on_fetch", &input.tmdb_auto_enrich_on_fetch);
    changes.put("tmdb_auto_lookup_all_new", &input.tmdb_auto_lookup_all_new);
    changes.put("tmdb_rate_limit", &input.tmdb_rate_limit);
    changes.put("tmdb_confidence_threshold", &input.tmdb_confidence_threshold);
    changes.put("tmdb_min_vote_count", &input.tmdb_min_vote_count);
    changes.put(
        "vod_stream_file_sync_name_filter_enabled",
        &input.vod_stream_file_sync_name_filter_enabled,
    );
    changes.put(
        "vod_stream_file_sync_name_filter_patterns",
        &input.vod_stream_file_sync_name_filter_patterns,
    );
    changes.put(
        "stream_file_sync_name_filter_enabled",
        &input.stream_file_sync_name_filter_enabled,
    );
    changes.put(
        "stream_file_sync_name_filter_patterns",
        &input.stream_file_sync_name_filter_patterns,
    );
    changes.put("aiostreams_rate_limit", &input.aiostreams_rate_limit);
    changes.put(
        "aiostreams_max_failover_candidates",
        &input.aiostreams_max_failover_candidates,
    );
    changes.put("mediaflow_proxy_url", &input.mediaflow_proxy_url);
    // A `?string` the numeric input fills: the digits as text
    if let Sometimes::Present(port) = &input.mediaflow_proxy_port {
        let port = port.map(|port| {
            if port.fract() == 0.0 {
                (port as i64).to_string()
            } else {
                port.to_string()
            }
        });
        changes.set("mediaflow_proxy_port", json!(port));
    }
    changes.put("mediaflow_proxy_password", &input.mediaflow_proxy_password);
    changes.put(
        "mediaflow_proxy_playlist_user_agent",
        &input.mediaflow_proxy_playlist_user_agent,
    );
    changes.put("mediaflow_proxy_user_agent", &input.mediaflow_proxy_user_agent);
    changes.put(
        "mediaflow_proxy_rewrite_stream_urls",
        &input.mediaflow_proxy_rewrite_stream_urls,
    );
    changes.put("sports_espn_enabled", &input.sports_espn_enabled);
    changes.put("sports_espn_api_url", &input.sports_espn_api_url);
    changes.put("sports_tsdb_enabled", &input.sports_tsdb_enabled);
    changes.put("sports_tsdb_api_key", &input.sports_tsdb_api_key);
    changes.put("sports_league_ids", &input.sports_league_ids);
    changes.save().await?;
    Ok(Redirect::back())
}

/// What a connection test sends: the fields it names.
#[laravel::input]
#[validate(anyone)]
pub struct ConnectionInput {
    tmdb_api_key: Option<String>,
    mediaflow_proxy_url: Option<String>,
    mediaflow_proxy_port: Option<Value>,
    mediaflow_proxy_password: Option<String>,
    sports_espn_api_url: Option<String>,
    sports_tsdb_api_key: Option<String>,
}

/// A connection test's outcome, as its notification.
fn answer(result: Result<String, String>) -> laravel::Result<Redirect> {
    match result {
        Ok(body) => toast("success", "Connection Successful", Some(&body))?,
        Err(body) => toast("error", "Connection Failed", Some(&body))?,
    }
    Ok(Redirect::back())
}

/// "Test connection" (TMDB): the entered key against TMDB's configuration endpoint.
pub async fn test_tmdb(user: Authenticated<User>, Valid(input): Valid<ConnectionInput>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let Some(api_key) = input.tmdb_api_key.filter(|key| !key.is_empty()) else {
        toast(
            "error",
            "API Key Required",
            Some("Please enter a TMDB API key to test the connection."),
        )?;
        return Ok(Redirect::back());
    };
    let response = client::get("https://api.themoviedb.org/3/configuration")
        .query([("api_key", api_key.as_str())])
        .timeout(10.seconds())
        .send()
        .await;
    answer(match response {
        Ok(_) => Ok(crate::support::lang::trans("Successfully connected to TMDB API!", &[])),
        Err(client::Error::Status(response)) => {
            let body: Value = serde_json::from_slice(response.bytes()).unwrap_or(Value::Null);
            let error = body
                .get("status_message")
                .map_or_else(|| "Unknown error".to_owned(), crate::support::json::to_string);
            Err(format!("TMDB API returned an error: {error}"))
        }
        Err(error) => Err(format!("Could not connect to TMDB API: {error}")),
    })
}

/// "Test Connection" (MediaFlow Proxy): the entered proxy's `/proxy/ip`.
pub async fn test_mediaflow(
    user: Authenticated<User>,
    Valid(input): Valid<ConnectionInput>,
) -> laravel::Result<Redirect> {
    admin(&user)?;
    let mut url = input
        .mediaflow_proxy_url
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_owned();
    if url.is_empty() {
        toast(
            "error",
            "Proxy URL Required",
            Some("Please enter a MediaFlow Proxy URL to test the connection."),
        )?;
        return Ok(Redirect::back());
    }
    match input.mediaflow_proxy_port {
        Some(Value::Number(port)) => url.push_str(&format!(":{port}")),
        Some(Value::String(port)) if !port.is_empty() => url.push_str(&format!(":{port}")),
        _ => {}
    }
    let mut request = client::get(format!("{url}/proxy/ip")).timeout(10.seconds());
    if let Some(password) = input.mediaflow_proxy_password.filter(|password| !password.is_empty()) {
        request = request.query([("api_password", password)]);
    }
    answer(match request.send().await {
        Ok(response) => {
            let bytes = response.bytes();
            let body: Value = serde_json::from_slice(bytes).unwrap_or(Value::Null);
            let ip = body.get("ip").filter(|ip| !ip.is_null()).map_or_else(
                || String::from_utf8_lossy(bytes).into_owned(),
                crate::support::json::to_string,
            );
            Ok(format!(
                "{}{ip}",
                crate::support::lang::trans("MediaFlow Proxy is reachable. Public IP: ", &[])
            ))
        }
        Err(client::Error::Status(response)) => {
            let body: Value = serde_json::from_slice(response.bytes()).unwrap_or(Value::Null);
            let error = ["detail", "message"]
                .iter()
                .find_map(|key| body.get(*key).filter(|value| !value.is_null()))
                .map_or_else(
                    || format!("HTTP {}", response.status().as_u16()),
                    crate::support::json::to_string,
                );
            Err(format!("MediaFlow Proxy returned an error: {error}"))
        }
        Err(error) => Err(format!("Could not reach MediaFlow Proxy: {error}")),
    })
}

/// "Test Connection" (ESPN): today's NFL scoreboard from the entered API URL.
pub async fn test_espn(user: Authenticated<User>, Valid(input): Valid<ConnectionInput>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let settings = GeneralSettings::load().await?;
    let espn = Espn::new(&settings, crate::support::app_time::instant());
    answer(
        espn.test_connection(input.sports_espn_api_url.as_deref())
            .await
            .map(|count| {
                crate::support::lang::trans(
                    "The sports API answered with :count NFL games for today.",
                    &[("count", &count.to_string())],
                )
            }),
    )
}

/// "Test Connection" (TheSportsDB): the NHL's teams, listed with the entered key.
pub async fn test_tsdb(user: Authenticated<User>, Valid(input): Valid<ConnectionInput>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let settings = GeneralSettings::load().await?;
    let the_sports_db = TheSportsDb::new(&settings, crate::support::app_time::instant(), settings.timezone());
    answer(
        the_sports_db
            .test_connection(input.sports_tsdb_api_key.as_deref())
            .await
            .map(|count| {
                crate::support::lang::trans(
                    "The key works: TheSportsDB listed :count NHL teams.",
                    &[("count", &count.to_string())],
                )
            }),
    )
}
