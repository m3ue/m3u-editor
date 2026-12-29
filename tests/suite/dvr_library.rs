//! `EnrichDvrMetadata` (`dvr.enrich`) and `IntegrateDvrRecordingToVod` (`dvr.integrate`): a
//! completed recording's TMDB/TVMaze metadata (both faked) and its place in the VOD library,
//! with generated stand-in art when no provider matched.
//!
//! Lookups are cached in the shared test Redis, so each test searches titles and show ids of
//! its own.

use app::dvr::enrich;
use app::dvr::library::{self, Integration};
use app::dvr::recording::{Recording, Setting};
use app::jobs::{EnrichDvrMetadata, GenerateDvrNfo, IntegrateDvrRecordingToVod};
use app::media::logos;
use app::models::Channel;
use app::support::settings::GeneralSettings;
use app::support::{hash, php_cache, url};
use hmac::{Hmac, KeyInit, Mac};
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel::{broadcast, queue};
use serde_json::{Value, json};

/// A plain `json` column, written as the PHP app writes it.
fn json_column(value: &Value) -> db::Raw {
    let encoded = app::support::json::json_encode_ascii(value);
    db::raw!("{encoded}::json")
}

/// A literal public address, so the private-network guard needs no DNS lookup.
const LOGO: &str = "https://93.184.215.16/espn-plus-58.png";

/// A 1x1 PNG, as the channel logo.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49,
    0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0, 0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D,
    0x1D, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn at(text: &str) -> Timestamp {
    text.parse().expect("a timestamp")
}

/// A name of this test's own, so cached lookups from other tests (or runs) don't answer it.
fn unique(name: &str) -> String {
    format!("{name} {}", &laravel::str::uuid().simple().to_string()[..8])
}

/// A TMDB/TVMaze show id of this test's own.
fn show_id() -> i64 {
    (laravel::str::uuid().as_u128() % 900_000_000) as i64 + 100_000_000
}

struct Fixture {
    user_id: i64,
    playlist_id: i64,
    setting_id: i64,
    channel_id: i64,
}

impl Fixture {
    async fn new(setting: Values) -> laravel::Result<Self> {
        let user_id: i64 = db::table("users")
            .insert_get_id(
                Values::new()
                    .set("name", "dvr")
                    .set("email", format!("dvr-{}@example.test", laravel::str::uuid()))
                    .set("password", "secret"),
                "id",
            )
            .await?;
        let playlist_id: i64 = db::table("playlists")
            .insert_get_id(
                Values::new()
                    .set("name", "TV")
                    .set("uuid", laravel::str::uuid().to_string())
                    .set("user_id", user_id),
                "id",
            )
            .await?;
        let setting_id = db::table("dvr_settings")
            .insert_get_id(
                setting
                    .set("user_id", user_id)
                    .set("playlist_id", playlist_id)
                    .set("storage_disk", "dvr"),
                "id",
            )
            .await?;
        // The channel recordings come from, its logo already in the logo proxy's cache
        let channel_id = db::table("channels")
            .insert_get_id(
                Values::new()
                    .set("user_id", user_id)
                    .set("playlist_id", playlist_id)
                    .set("name", "ESPN+ 58")
                    .set("title", "ESPN+ 58")
                    .set("logo_type", "channel")
                    .set("logo_internal", LOGO)
                    .set("is_vod", false),
                "id",
            )
            .await?;
        Ok(Self {
            user_id,
            playlist_id,
            setting_id,
            channel_id,
        })
    }

    /// A completed recording, from the fixture's channel unless `values` says otherwise.
    async fn recording(&self, title: &str, values: impl FnOnce(Values) -> Values) -> laravel::Result<i64> {
        db::table("dvr_recordings")
            .insert_get_id(
                values(
                    Values::new()
                        .set("uuid", laravel::str::uuid())
                        .set("user_id", self.user_id)
                        .set("dvr_setting_id", self.setting_id)
                        .set("channel_id", self.channel_id)
                        .set("title", title)
                        .set("status", "completed")
                        .set("file_path", format!("library/{title}.ts"))
                        .set("scheduled_start", at("2026-11-12T19:00:00Z"))
                        .set("scheduled_end", at("2026-11-12T21:00:00Z"))
                        .set("programme_start", at("2026-11-12T19:00:00Z")),
                ),
                "id",
            )
            .await
    }

    async fn row(&self, id: i64) -> laravel::Result<Recording> {
        Ok(Recording::find(id).await?.expect("the recording"))
    }

    async fn enrich(&self, id: i64) -> laravel::Result<Recording> {
        let recording = self.row(id).await?;
        let setting = Setting::find(self.setting_id).await?;
        let timezone = GeneralSettings::load().await?.timezone();
        enrich::enrich(&recording, setting.as_ref(), &timezone).await?;
        self.row(id).await
    }

    async fn integrate(&self, id: i64) -> laravel::Result<()> {
        let recording = self.row(id).await?;
        let setting = Setting::find(self.setting_id).await?;
        let settings = GeneralSettings::load().await?;
        let timezone = settings.timezone();
        Integration::new(&settings, &timezone)
            .integrate(&recording, setting.as_ref())
            .await
    }

    /// The VOD channel a recording became, as `(name, logo, tmdb_id, year, url, info)`.
    async fn movie(&self, id: i64) -> laravel::Result<Option<Movie>> {
        db::table("channels")
            .select([
                "name",
                "logo",
                "tmdb_id",
                "year",
                "url",
                "info",
                "is_vod",
                "playlist_id",
                "container_extension",
            ])
            .filter(col("dvr_recording_id").eq(id))
            .first()
            .await
    }

    async fn episodes(&self, id: i64) -> laravel::Result<Vec<EpisodeRow>> {
        db::table("episodes")
            .select([
                "id",
                "series_id",
                "season_id",
                "season",
                "episode_num",
                "title",
                "url",
                "plot",
                "info",
            ])
            .filter(col("dvr_recording_id").eq(id))
            .get()
            .await
    }

    async fn series(&self) -> laravel::Result<Vec<SeriesRow>> {
        db::table("series")
            .select([
                "id",
                "name",
                "cover",
                "plot",
                "release_date",
                "tmdb_id",
                "backdrop_path",
                "metadata",
                "last_modified",
            ])
            .filter(col("playlist_id").eq(self.playlist_id) & col("import_batch_no").eq("dvr"))
            .order_by(col("id").asc())
            .get()
            .await
    }

    async fn episode_count(&self, season_id: i64) -> laravel::Result<Option<i32>> {
        Ok(db::table("seasons")
            .filter(col("id").eq(season_id))
            .value::<Option<i32>>("episode_count")
            .await?
            .flatten())
    }

    async fn set_tmdb_key(&self) -> laravel::Result<()> {
        db::table("settings")
            .filter(col("group").eq("general") & col("name").eq("tmdb_api_key"))
            .delete()
            .await?;
        db::table("settings")
            .upsert(
                vec![
                    Values::new()
                        .set("group", "general")
                        .set("name", "tmdb_api_key")
                        .set("payload", db::raw!("'\"global-key\"'::json")),
                ],
                ["group", "name"],
                ["payload", "locked"],
            )
            .await?;
        Ok(())
    }
}

#[derive(Debug, laravel::db::FromRow)]
struct Movie {
    name: Option<String>,
    logo: Option<String>,
    tmdb_id: Option<String>,
    year: Option<String>,
    url: Option<String>,
    info: Option<Value>,
    is_vod: Option<bool>,
    playlist_id: Option<i64>,
    container_extension: Option<String>,
}

#[derive(Debug, laravel::db::FromRow)]
struct EpisodeRow {
    id: i64,
    series_id: Option<i64>,
    season_id: i64,
    season: Option<i32>,
    episode_num: Option<i32>,
    title: Option<String>,
    url: Option<String>,
    plot: Option<String>,
    info: Option<Value>,
}

#[derive(Debug, laravel::db::FromRow)]
struct SeriesRow {
    id: i64,
    name: Option<String>,
    cover: Option<String>,
    plot: Option<String>,
    release_date: Option<String>,
    tmdb_id: Option<String>,
    backdrop_path: Option<Value>,
    metadata: Option<Value>,
    last_modified: Option<Timestamp>,
}

fn metadata(recording: &Recording) -> Value {
    recording.metadata.clone().unwrap_or(Value::Null)
}

/// TMDB's search (and TVMaze's) finding nothing.
fn no_matches() -> client::HttpFake {
    client::fake()
        .with("*/search/tv*", json!({"results": []}))
        .with("*/search/movie*", json!({"results": []}))
        .with("*/singlesearch/shows*", 404)
}

/// The channel logo, fetched when the integration checks it can be used.
fn with_logo(http: client::HttpFake) -> client::HttpFake {
    http.with(
        LOGO,
        client::response()
            .header("Content-Type", "image/png")
            .body(PNG.to_vec()),
    )
}

fn tmdb_setting() -> Values {
    Values::new()
        .set("enable_metadata_enrichment", true)
        .set("tmdb_api_key", "test-tmdb-key")
}

// Pass 1: the show

#[laravel::test]
async fn stores_the_tmdb_show_and_falls_back_to_tvmaze(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(tmdb_setting()).await?;
    let (title, other) = (unique("Breaking Bad"), unique("Better Call Saul"));
    let (tmdb_id, tvmaze_id) = (show_id(), show_id());
    let _http = client::fake()
        .with(
            &format!("*/search/tv*{}*", url::rawurlencode(&title)),
            json!({"results": [{
                "id": tmdb_id, "name": title, "overview": "A chemistry teacher turns to crime.",
                "poster_path": "/poster.jpg", "backdrop_path": "/backdrop.jpg", "first_air_date": "2008-01-20",
            }]}),
        )
        .with("*/search/tv*", json!({"results": []}))
        .with("*/search/movie*", json!({"results": []}))
        .with(
            "*/singlesearch/shows*",
            json!({
                "id": tvmaze_id, "name": other, "summary": "<p>A lawyer &amp; a con.</p>",
                "image": {"original": "https://tvmaze.test/poster.jpg"}, "premiered": "2015-02-08",
                "genres": ["Drama", "Crime"], "network": {"name": "AMC"},
            }),
        )
        .prevent_stray_requests();

    let matched = fixture.recording(&title, |values| values).await?;
    let tmdb = metadata(&fixture.enrich(matched).await?)["tmdb"].clone();
    assert_eq!(tmdb["id"], tmdb_id);
    assert_eq!(tmdb["type"], "tv");
    assert_eq!(tmdb["name"], title.as_str());
    assert_eq!(tmdb["poster_url"], "https://image.tmdb.org/t/p/w500/poster.jpg");

    let fallback = fixture.recording(&other, |values| values).await?;
    let metadata = metadata(&fixture.enrich(fallback).await?);
    assert_eq!(metadata["tvmaze"]["id"], tvmaze_id);
    assert_eq!(metadata["tvmaze"]["overview"], "A lawyer & a con.");
    assert_eq!(metadata["tvmaze"]["network"], "AMC");
    assert!(metadata.get("tmdb").is_none());
    Ok(())
}

#[laravel::test]
async fn caches_confirmed_misses_and_not_failures(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(tmdb_setting()).await?;

    // A confirmed miss on all three searches is cached, so the second recording asks nothing
    let missing = unique("No Such Show Ever");
    let http = no_matches().prevent_stray_requests();
    for _ in 0..2 {
        let id = fixture.recording(&missing, |values| values).await?;
        fixture.enrich(id).await?;
    }
    http.assert_sent_count(3);
    let tvmaze_key = format!("dvr.tvmaze.{}", hash::md5(&missing));
    assert_eq!(php_cache::get(&tvmaze_key).await, Some(Value::Bool(false)));
    drop(http);

    // Rate limits and outages aren't cached, so the next recording asks again and matches
    let flaky = unique("Some Show");
    let id = show_id();
    let _http = client::fake()
        .with(
            "*/search/tv*",
            client::sequence()
                .push(client::response().status(429))
                .push(json!({"results": [{"id": id, "name": flaky}]})),
        )
        .with("*/search/movie*", client::response().status(429))
        .with("*/singlesearch/shows*", client::response().status(503))
        .prevent_stray_requests();
    let first = fixture.recording(&flaky, |values| values).await?;
    assert_eq!(metadata(&fixture.enrich(first).await?), Value::Null);
    assert!(!php_cache::has(&format!("dvr.tmdb.{}", hash::md5(&flaky))).await);
    assert!(!php_cache::has(&format!("dvr.tvmaze.{}", hash::md5(&flaky))).await);
    let second = fixture.recording(&flaky, |values| values).await?;
    assert_eq!(metadata(&fixture.enrich(second).await?)["tmdb"]["id"], id);
    Ok(())
}

#[laravel::test]
async fn ranks_tmdb_results_by_exact_title_then_popularity(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(tmdb_setting()).await?;
    let matched = async |title: &str, tv: Value, movie: Option<Value>| -> laravel::Result<(Value, client::HttpFake)> {
        let mut http = client::fake().with("*/search/tv*", json!({"results": tv}));
        if let Some(movie) = movie {
            http = http.with("*/search/movie*", movie);
        }
        let http = http.with("*/singlesearch/shows*", 404).prevent_stray_requests();
        let id = fixture.recording(title, |values| values).await?;
        Ok((metadata(&fixture.enrich(id).await?)["tmdb"].clone(), http))
    };

    // An exact name beats a more popular fuzzy one, case aside
    let office = unique("The Office");
    let (tmdb, _) = matched(
        &office,
        json!([
            {"id": 2001, "name": format!("{office} (UK)"), "popularity": 95.0},
            {"id": 2316, "name": office.to_uppercase(), "popularity": 90.0},
        ]),
        Some(json!({"results": []})),
    )
    .await?;
    assert_eq!(tmdb["id"], 2316);

    // An exact TV match skips the movie search
    let exact = unique("Exact Show");
    let (tmdb, http) = matched(&exact, json!([{"id": 7, "name": exact}]), None).await?;
    assert_eq!(tmdb["type"], "tv");
    http.assert_not_sent(|request| request.url().contains("/search/movie"));

    // An exact movie title beats a fuzzy TV match
    let heat = unique("Heat");
    let (tmdb, _) = matched(
        &heat,
        json!([{"id": 11, "name": format!("{heat} Wave"), "popularity": 50.0}]),
        Some(json!({"results": [{"id": 949, "title": heat, "popularity": 40.0, "release_date": "1995-12-15"}]})),
    )
    .await?;
    assert_eq!((tmdb["type"].clone(), tmdb["id"].clone()), (json!("movie"), json!(949)));
    assert_eq!(tmdb["release_date"], "1995-12-15");

    // A fuzzy TV match stays when no movie matches exactly, or the movie search fails
    for movie in [
        json!({"results": [{"id": 22, "title": "Severance Package", "popularity": 60.0}]}),
        json!({"status_message": "down"}),
    ] {
        let severance = unique("Severance");
        let failing = movie.get("results").is_none();
        let tv = json!([{"id": 11, "name": format!("{severance} Pay"), "popularity": 50.0}]);
        let mut http = client::fake().with("*/search/tv*", json!({"results": tv}));
        http = if failing {
            http.with("*/search/movie*", client::response().status(500).json(movie))
        } else {
            http.with("*/search/movie*", movie)
        };
        let _http = http.prevent_stray_requests();
        let id = fixture.recording(&severance, |values| values).await?;
        let tmdb = metadata(&fixture.enrich(id).await?)["tmdb"].clone();
        assert_eq!((tmdb["type"].clone(), tmdb["id"].clone()), (json!("tv"), json!(11)));
    }

    // Without an exact name the most popular wins, then TMDB's order
    let popular = unique("Severance");
    let (tmdb, _) = matched(
        &popular,
        json!([
            {"id": 1, "name": "Severance Pay", "popularity": 5.0},
            {"id": 2, "name": "Severance: The Aftermath", "popularity": 50.0},
            {"id": 3, "name": "A Severance Story", "popularity": 12.0},
        ]),
        Some(json!({"results": []})),
    )
    .await?;
    assert_eq!(tmdb["id"], 2);
    let tied = unique("Foo Bar");
    let (tmdb, _) = matched(
        &tied,
        json!([{"id": 10, "name": "Foo Bar Alpha", "popularity": 1.0}, {"id": 11, "name": "Foo Bar Beta", "popularity": 1.0}]),
        Some(json!({"results": []})),
    )
    .await?;
    assert_eq!(tmdb["id"], 10);
    Ok(())
}

// Passes 2 and 2b: numbers from the EPG

#[laravel::test]
async fn backfills_numbers_from_the_epg(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(tmdb_setting()).await?;
    let _http = no_matches().prevent_stray_requests();
    let numbers = async |values: Values| -> laravel::Result<Recording> {
        let id = fixture.recording(&unique("Some Show"), |_| values).await?;
        fixture.enrich(id).await
    };
    let base = |fixture: &Fixture| {
        Values::new()
            .set("uuid", laravel::str::uuid())
            .set("user_id", fixture.user_id)
            .set("dvr_setting_id", fixture.setting_id)
            .set("title", unique("Some Show"))
            .set("status", "completed")
            .set("scheduled_start", at("2026-11-12T19:00:00Z"))
            .set("scheduled_end", at("2026-11-12T21:00:00Z"))
    };
    let programme = |episode_num: &str| json_column(&json!({"episode_num": episode_num}));

    let parsed = numbers(base(&fixture).set("epg_programme_data", programme("S02E05"))).await?;
    assert_eq!((parsed.season, parsed.episode), (Some(2), Some(5)));
    let parsed = numbers(base(&fixture).set("epg_programme_data", programme("2.4."))).await?;
    assert_eq!((parsed.season, parsed.episode), (Some(3), Some(5)));
    let kept = numbers(
        base(&fixture)
            .set("season", 1_i16)
            .set("episode", 3_i16)
            .set("epg_programme_data", programme("S02E05")),
    )
    .await?;
    assert_eq!((kept.season, kept.episode), (Some(1), Some(3)));
    let none =
        numbers(base(&fixture).set("epg_programme_data", json_column(&json!({"epg_channel_id": "test.ch"})))).await?;
    assert_eq!((none.season, none.episode), (None, None));

    // A description prefix gives the numbers and, without a subtitle, the episode title
    let described = numbers(base(&fixture).set(
        "description",
        "S01 E06 Landfall\nAfter a breakthrough, Cameron is at odds with Gordon.",
    ))
    .await?;
    assert_eq!((described.season, described.episode), (Some(1), Some(6)));
    assert_eq!(described.subtitle.as_deref(), Some("Landfall"));
    assert_eq!(
        described.description.as_deref(),
        Some("After a breakthrough, Cameron is at odds with Gordon.")
    );
    let dashed = numbers(base(&fixture).set("description", "1x03 - The One Where They Argue\nPlot stuff...")).await?;
    assert_eq!((dashed.season, dashed.episode), (Some(1), Some(3)));
    assert_eq!(dashed.subtitle.as_deref(), Some("The One Where They Argue"));
    let subtitled = numbers(
        base(&fixture)
            .set("description", "S03E01 Pilot\nSynopsis...")
            .set("subtitle", "Existing Subtitle"),
    )
    .await?;
    assert_eq!((subtitled.season, subtitled.episode), (Some(3), Some(1)));
    assert_eq!(subtitled.subtitle.as_deref(), Some("Existing Subtitle"));
    let stripped = numbers(base(&fixture).set(
        "description",
        "S05E12: Season Finale. The big confrontation happens at dawn.",
    ))
    .await?;
    assert_eq!(
        stripped.description.as_deref(),
        Some("The big confrontation happens at dawn.")
    );
    Ok(())
}

// Pass 2.5: numbers from the air date

#[laravel::test]
async fn resolves_numbers_from_the_one_episode_that_aired_that_day(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(tmdb_setting()).await?;
    let (single, ambiguous) = (show_id(), show_id());
    let (halt, other) = (unique("Halt and Catch Fire"), unique("Ambiguous Show"));
    let _http = client::fake()
        .with(
            &format!("*/search/tv*{}*", url::rawurlencode(&halt)),
            json!({"results": [{"id": single, "name": halt}]}),
        )
        .with(
            &format!("*/search/tv*{}*", url::rawurlencode(&other)),
            json!({"results": [{"id": ambiguous, "name": other}]}),
        )
        .with(
            &format!("*/tv/{single}?*"),
            json!({"seasons": [{"season_number": 0}, {"season_number": 1}]}),
        )
        .with(
            &format!("*/tv/{single}/season/1?*"),
            json!({"episodes": [
                {"episode_number": 1, "air_date": "2014-06-01"},
                {"episode_number": 6, "air_date": "2014-07-06"},
            ]}),
        )
        .with(&format!("*/tv/{single}/season/1/episode/6*"), 404)
        .with(
            &format!("*/tv/{ambiguous}?*"),
            json!({"seasons": [{"season_number": 1}, {"season_number": 2}]}),
        )
        .with(
            &format!("*/tv/{ambiguous}/season/1?*"),
            json!({"episodes": [{"episode_number": 5, "air_date": "2025-06-01"}]}),
        )
        .with(
            &format!("*/tv/{ambiguous}/season/2?*"),
            json!({"episodes": [{"episode_number": 3, "air_date": "2025-06-01"}]}),
        )
        .prevent_stray_requests();

    let id = fixture
        .recording(&halt, |values| {
            values.set("programme_start", at("2014-07-06T21:00:00Z"))
        })
        .await?;
    let resolved = fixture.enrich(id).await?;
    assert_eq!((resolved.season, resolved.episode), (Some(1), Some(6)));

    // Two episodes that day: left to the integration's date-based number
    let id = fixture
        .recording(&other, |values| {
            values.set("programme_start", at("2025-06-01T20:00:00Z"))
        })
        .await?;
    let unresolved = fixture.enrich(id).await?;
    assert_eq!((unresolved.season, unresolved.episode), (None, None));
    Ok(())
}

// Pass 3: the episode

#[laravel::test]
async fn fetches_the_episode_once_its_numbers_are_known(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(tmdb_setting()).await?;
    let (tmdb_id, tvmaze_id) = (show_id(), show_id());
    let (title, untracked) = (unique("Breaking Bad"), unique("Pilot Show"));
    let http = client::fake()
        .with(
            &format!("*/search/tv*{}*", url::rawurlencode(&title)),
            json!({"results": [{"id": tmdb_id, "name": title}]}),
        )
        .with(
            &format!("*/tv/{tmdb_id}/season/2/episode/5*"),
            json!({"id": 62090, "name": "Breakage", "still_path": "/still5.jpg", "air_date": "2009-03-08"}),
        )
        .with(
            "*/singlesearch/shows*",
            json!({"id": tvmaze_id, "name": untracked, "summary": null, "image": null}),
        )
        .with(
            &format!("*/shows/{tvmaze_id}/episodebynumber*"),
            json!({"id": 9999, "name": "Pilot", "summary": "<p>Episode summary.</p>",
                   "image": {"original": "https://tvmaze.com/ep.jpg", "medium": null}, "airdate": "2008-01-20"}),
        )
        .prevent_stray_requests();

    // Numbers backfilled from the EPG, then the TMDB episode
    let id = fixture
        .recording(&title, |values| {
            values.set("epg_programme_data", json_column(&json!({"episode_num": "S02E05"})))
        })
        .await?;
    let recording = fixture.enrich(id).await?;
    assert_eq!((recording.season, recording.episode), (Some(2), Some(5)));
    let episode = metadata(&recording)["tmdb_episode"].clone();
    assert_eq!(episode["id"], 62090);
    assert_eq!(episode["name"], "Breakage");
    assert_eq!(episode["still_url"], "https://image.tmdb.org/t/p/w300/still5.jpg");
    assert_eq!(episode["season_number"], 2);

    // Without a TMDB key, TVMaze for both
    Setting::query()
        .filter(Setting::id.eq(fixture.setting_id))
        .update_values(Values::new().set("tmdb_api_key", None::<String>))
        .await?;
    let id = fixture
        .recording(&untracked, |values| values.set("season", 1_i16).set("episode", 1_i16))
        .await?;
    let metadata = metadata(&fixture.enrich(id).await?);
    assert_eq!(metadata["tvmaze_episode"]["id"], 9999);
    assert_eq!(metadata["tvmaze_episode"]["summary"], "Episode summary.");
    assert_eq!(metadata["tvmaze_episode"]["image"], "https://tvmaze.com/ep.jpg");
    http.assert_not_sent(|request| {
        request
            .url()
            .contains(&format!("/search/tv?api_key=&query={}", url::rawurlencode(&untracked)))
    });
    Ok(())
}

#[laravel::test]
async fn skips_the_episode_without_numbers(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(tmdb_setting()).await?;
    let http = no_matches().prevent_stray_requests();
    let id = fixture.recording(&unique("Test Show"), |values| values).await?;
    assert_eq!(metadata(&fixture.enrich(id).await?), Value::Null);
    http.assert_sent_count(3);
    Ok(())
}

// The library

#[laravel::test]
async fn files_a_movie_as_a_vod_channel(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(Values::new()).await?;
    let _http = with_logo(client::fake()).prevent_stray_requests();
    let id = fixture
        .recording("Inception", |values| {
            values.set(
                "metadata",
                json_column(&json!({"tmdb": {"id": 27205, "type": "movie", "name": "Inception", "overview": "A thief.", "poster_url": "https://tmdb.test/p.jpg", "backdrop_url": "https://tmdb.test/b.jpg", "release_date": "2010-07-16"}})),
            )
        })
        .await?;
    fixture.integrate(id).await?;
    fixture.integrate(id).await?;

    let movie = fixture.movie(id).await?.expect("a VOD channel");
    assert_eq!(movie.name.as_deref(), Some("Inception"));
    assert_eq!(movie.is_vod, Some(true));
    assert_eq!(movie.playlist_id, Some(fixture.playlist_id));
    assert_eq!(movie.container_extension.as_deref(), Some("ts"));
    assert_eq!(movie.tmdb_id.as_deref(), Some("27205"));
    assert_eq!(movie.year.as_deref(), Some("2010"));
    assert_eq!(movie.logo.as_deref(), Some("https://tmdb.test/p.jpg"));
    let info = movie.info.expect("info");
    assert_eq!(info["cover_big"], "https://tmdb.test/p.jpg");
    assert_eq!(info["backdrop_path"], json!(["https://tmdb.test/b.jpg"]));
    assert_eq!(info["plot"], "A thief.");
    assert!(info.get("genre").is_none() && info.get("dvr_fallback").is_none());

    // Signed for this recording on the app URL, as `URL::signedRoute()` signs it
    let uuid = fixture.row(id).await?.uuid;
    let path = format!("/dvr/signed/{uuid}.ts");
    let mut mac = <Hmac<sha2::Sha256> as KeyInit>::new_from_slice(
        laravel::config().app.key.clone().unwrap_or_default().as_bytes(),
    )
    .expect("a key");
    mac.update(path.as_bytes());
    assert_eq!(
        movie.url.as_deref(),
        Some(
            format!(
                "{}{path}?signature={}",
                url::console_root(),
                hex::encode(mac.finalize().into_bytes())
            )
            .as_str()
        )
    );
    let count: u64 = db::table("channels")
        .filter(col("dvr_recording_id").eq(id))
        .count()
        .await?;
    assert_eq!(count, 1);
    // In the playlist's "DVR Recordings" VOD group
    let group: Option<String> = db::table("channels")
        .filter(col("dvr_recording_id").eq(id))
        .value("group")
        .await?;
    assert_eq!(group.as_deref(), Some("DVR Recordings"));
    Ok(())
}

#[laravel::test]
async fn gives_unmatched_movies_generated_art_and_recording_details(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(Values::new()).await?;
    let _http = with_logo(client::fake()).prevent_stray_requests();
    let id = fixture
        .recording("Fairfield vs. Seton Hall", |values| {
            values
                .set("duration_seconds", 7384)
                .set("epg_programme_data", json_column(&json!({"category": "TV Movie"})))
        })
        .await?;
    fixture.integrate(id).await?;

    let movie = fixture.movie(id).await?.expect("a VOD channel");
    let poster = app::dvr::artwork::url(app::dvr::artwork::POSTER, LOGO);
    assert!(poster.contains("/dvr/artwork/poster/"));
    assert_eq!(movie.name.as_deref(), Some("Fairfield vs. Seton Hall (Nov 12, 2026)"));
    assert_eq!(movie.logo.as_deref(), Some(poster.as_str()));
    let info = movie.info.expect("info");
    assert_eq!(info["movie_image"], poster.as_str());
    assert_eq!(info["cover_big"], poster.as_str());
    assert_eq!(
        info["backdrop_path"],
        json!([app::dvr::artwork::url(app::dvr::artwork::BACKDROP, LOGO)])
    );
    assert_eq!(info["clearlogo"], LOGO);
    assert_eq!(info["genre"], "TV Movie");
    assert_eq!(info["duration_secs"], 7384);
    assert_eq!(info["duration"], "02:03:04");
    let plot = info["plot"].as_str().expect("a plot");
    assert!(
        plot.starts_with("Recorded ") && plot.ends_with(" on ESPN+ 58."),
        "{plot}"
    );
    assert_eq!(
        info["dvr_fallback"],
        json!([
            "plot",
            "cover_big",
            "movie_image",
            "backdrop_path",
            "clearlogo",
            "genre",
            "logo"
        ])
    );

    // A match without a poster still gets the generated art, its plot kept
    let id = fixture
        .recording("Signing Off", |values| {
            values.set(
                "metadata",
                json_column(&json!({"tmdb": {"id": 257469, "type": "movie", "name": "Signing Off", "overview": "Plot.", "poster_url": null, "backdrop_url": null}})),
            )
        })
        .await?;
    fixture.integrate(id).await?;
    let movie = fixture.movie(id).await?.expect("a VOD channel");
    assert_eq!(movie.tmdb_id.as_deref(), Some("257469"));
    assert_eq!(movie.logo.as_deref(), Some(poster.as_str()));
    let info = movie.info.expect("info");
    assert_eq!(info["plot"], "Plot.");
    assert_eq!(
        info["dvr_fallback"],
        json!(["cover_big", "movie_image", "backdrop_path", "clearlogo", "logo"])
    );

    // TVMaze's poster and premiere when TMDB has nothing
    let id = fixture
        .recording("Unknown Show", |values| {
            values.set(
                "metadata",
                json_column(&json!({"tvmaze": {"id": 123, "name": "Unknown Show", "overview": "TVMaze plot", "poster_url": "https://tvmaze.test/poster.jpg", "premiered": "2025-01-02"}})),
            )
        })
        .await?;
    fixture.integrate(id).await?;
    let movie = fixture.movie(id).await?.expect("a VOD channel");
    assert_eq!(movie.logo.as_deref(), Some("https://tvmaze.test/poster.jpg"));
    assert_eq!(movie.year.as_deref(), Some("2025"));
    let info = movie.info.expect("info");
    assert_eq!(info["plot"], "TVMaze plot");
    assert_eq!(info["release_date"], "2025-01-02");
    assert_eq!(info["tmdb_id"], Value::Null);
    Ok(())
}

#[laravel::test]
async fn files_tv_recordings_as_episodes_of_one_series(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(Values::new()).await?;
    let _http = with_logo(client::fake()).prevent_stray_requests();
    let tmdb = json!({"tmdb": {"id": 1396, "type": "tv", "name": "Breaking Bad", "overview": "A teacher.", "poster_url": "https://tmdb.test/poster.jpg", "backdrop_url": "https://tmdb.test/backdrop.jpg", "first_air_date": "2008-01-20"}});
    let mut matched = tmdb.clone();
    matched["tmdb_episode"] = json!({"id": 62086});
    let first = fixture
        .recording("Breaking Bad", |values| {
            values
                .set("season", 1_i16)
                .set("episode", 1_i16)
                .set("subtitle", "Pilot")
                .set("metadata", json_column(&tmdb))
        })
        .await?;
    let second = fixture
        .recording("Breaking Bad", |values| {
            values
                .set("season", 1_i16)
                .set("episode", 2_i16)
                .set("metadata", json_column(&matched))
        })
        .await?;
    fixture.integrate(first).await?;
    fixture.integrate(first).await?;
    fixture.integrate(second).await?;

    let series = fixture.series().await?;
    assert_eq!(series.len(), 1);
    let series = &series[0];
    assert_eq!(series.name.as_deref(), Some("Breaking Bad"));
    assert_eq!(series.tmdb_id.as_deref(), Some("1396"));
    assert_eq!(series.cover.as_deref(), Some("https://tmdb.test/poster.jpg"));
    assert_eq!(series.backdrop_path, Some(json!(["https://tmdb.test/backdrop.jpg"])));
    assert_eq!(series.release_date.as_deref(), Some("2008-01-20"));
    let metadata = series.metadata.clone().expect("metadata");
    assert!(metadata.get("clearlogo").is_none() && metadata.get("dvr_fallback").is_none());

    let episodes = fixture.episodes(first).await?;
    assert_eq!(episodes.len(), 1);
    let episode = &episodes[0];
    assert_eq!((episode.season, episode.episode_num), (Some(1), Some(1)));
    assert_eq!(episode.series_id, Some(series.id));
    assert_eq!(episode.title.as_deref(), Some("S01E01 - Pilot"));
    assert_eq!(episode.plot.as_deref(), Some("A teacher."));
    let info = episode.info.clone().expect("info");
    assert_eq!(info["movie_image"], "https://tmdb.test/poster.jpg");
    // Never its show's (#2000)
    assert_eq!(info["tmdb_id"], Value::Null);
    assert!(episode.url.as_deref().is_some_and(|url| url.contains("/dvr/signed/")));
    let other = &fixture.episodes(second).await?[0];
    assert_eq!(other.info.as_ref().expect("info")["tmdb_id"], 62086);
    assert_eq!(other.season_id, episode.season_id);
    assert_eq!(fixture.episode_count(episode.season_id).await?, Some(2));
    let _ = episode.id;
    Ok(())
}

#[laravel::test]
async fn files_unmatched_tv_recordings_with_dated_titles_and_stand_in_art(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(Values::new()).await?;
    let _http = with_logo(client::fake()).prevent_stray_requests();
    // A season without an episode: the air date's MMDD, the date in the title
    let daily = fixture
        .recording("CNN News", |values| {
            values
                .set("season", 1_i16)
                .set("programme_start", at("2026-04-21T12:00:00Z"))
        })
        .await?;
    fixture.integrate(daily).await?;
    let episode = &fixture.episodes(daily).await?[0];
    assert_eq!(episode.title.as_deref(), Some("CNN News (Apr 21, 2026)"));
    assert_eq!(episode.episode_num, Some(421));
    assert!(fixture.movie(daily).await?.is_none());

    let series = &fixture.series().await?[0];
    assert!(
        series
            .cover
            .as_deref()
            .is_some_and(|cover| cover.contains("/dvr/artwork/poster/"))
    );
    assert_eq!(series.metadata.as_ref().expect("metadata")["clearlogo"], LOGO);
    let first_modified = series.last_modified;
    assert!(first_modified.is_some());

    // TVMaze's name and art when TMDB has nothing
    let id = fixture
        .recording("Some TV Show", |values| {
            values.set("season", 1_i16).set("episode", 1_i16).set(
                "metadata",
                json_column(&json!({"tvmaze": {"id": 456, "name": "Some TV Show", "overview": "TVMaze plot", "poster_url": "https://tvmaze.test/show.jpg", "premiered": "2022-03-10"}})),
            )
        })
        .await?;
    fixture.integrate(id).await?;
    let series = fixture.series().await?;
    let tvmaze = series
        .iter()
        .find(|series| series.name.as_deref() == Some("Some TV Show"))
        .expect("the series");
    assert_eq!(tvmaze.cover.as_deref(), Some("https://tvmaze.test/show.jpg"));
    assert_eq!(tvmaze.plot.as_deref(), Some("TVMaze plot"));
    assert_eq!(tvmaze.release_date.as_deref(), Some("2022-03-10"));
    assert_eq!(tvmaze.tmdb_id, None);
    assert_eq!(tvmaze.metadata.as_ref().expect("metadata")["tvmaze"]["id"], 456);
    Ok(())
}

#[laravel::test]
async fn upgrades_stand_in_series_art_when_a_match_arrives(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(Values::new()).await?;
    let _http = with_logo(client::fake()).prevent_stray_requests();
    let unmatched = fixture
        .recording("Late Match", |values| values.set("season", 1_i16).set("episode", 1_i16))
        .await?;
    fixture.integrate(unmatched).await?;
    let matched = fixture
        .recording("Late Match", |values| {
            values.set("season", 1_i16).set("episode", 2_i16).set(
                "metadata",
                json_column(&json!({"tmdb": {"id": 5, "type": "tv", "name": "Late Match", "poster_url": "https://tmdb.test/poster.jpg", "backdrop_url": null}})),
            )
        })
        .await?;
    fixture.integrate(matched).await?;

    let series = fixture.series().await?;
    assert_eq!(series.len(), 1);
    let series = &series[0];
    assert_eq!(series.cover.as_deref(), Some("https://tmdb.test/poster.jpg"));
    assert_eq!(series.tmdb_id.as_deref(), Some("5"));
    // The generated backdrop stays a stand-in; the channel title logo goes with the poster
    assert_eq!(
        series.backdrop_path,
        Some(json!([app::dvr::artwork::url(app::dvr::artwork::BACKDROP, LOGO)]))
    );
    let metadata = series.metadata.clone().expect("metadata");
    assert!(metadata.get("clearlogo").is_none());
    assert_eq!(metadata["dvr_fallback"], json!(["backdrop_path"]));

    // A series still using the bare channel logo as its cover gets the generated art
    let existing: i64 = db::table("series")
        .insert_get_id(
            Values::new()
                .set("name", "Catfish")
                .set("playlist_id", fixture.playlist_id)
                .set("user_id", fixture.user_id)
                .set("cover", LOGO)
                .set("import_batch_no", "provider"),
            "id",
        )
        .await?;
    let id = fixture
        .recording("Catfish", |values| values.set("season", 6_i16).set("episode", 8_i16))
        .await?;
    fixture.integrate(id).await?;
    let cover: Option<String> = db::table("series")
        .filter(col("id").eq(existing))
        .value("cover")
        .await?;
    assert!(cover.is_some_and(|cover| cover.contains("/dvr/artwork/poster/")));
    Ok(())
}

#[laravel::test]
async fn stores_the_tmdb_title_logo_of_a_new_match(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(Values::new()).await?;
    fixture.set_tmdb_key().await?;
    let http = with_logo(client::fake())
        .with(
            "*/tv/2190?*",
            json!({"id": 2190, "name": "South Park", "images": {"logos": [{"file_path": "/logo.png", "iso_639_1": "en"}]}}),
        )
        .with(
            "*/movie/42?*",
            json!({"id": 42, "title": "Matched", "images": {"logos": [{"file_path": "/movie-logo.png", "iso_639_1": "en"}]}}),
        )
        .with("*/tv/2190/season/27*", 404)
        .prevent_stray_requests();
    let south_park =
        json!({"tmdb": {"id": 2190, "type": "tv", "name": "South Park", "poster_url": "https://tmdb.test/poster.jpg"}});
    for episode in [1_i16, 2] {
        let id = fixture
            .recording("South Park", |values| {
                values
                    .set("season", 27_i16)
                    .set("episode", episode)
                    .set("metadata", json_column(&south_park))
            })
            .await?;
        fixture.integrate(id).await?;
    }
    let series = &fixture.series().await?[0];
    let clearlogo = series.metadata.as_ref().expect("metadata")["clearlogo"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(clearlogo.ends_with("/logo.png"), "{clearlogo}");
    // Looked up once, when the series was added
    assert_eq!(
        http.sent()
            .iter()
            .filter(|request| request.url().contains("/tv/2190?"))
            .count(),
        1
    );

    let movie = fixture
        .recording("Matched", |values| {
            values.set(
                "metadata",
                json_column(&json!({"tmdb": {"id": 42, "type": "movie", "name": "Matched", "poster_url": "https://tmdb.test/p.jpg"}})),
            )
        })
        .await?;
    fixture.integrate(movie).await?;
    fixture.integrate(movie).await?;
    let info = fixture.movie(movie).await?.expect("a VOD channel").info.expect("info");
    assert!(
        info["clearlogo"]
            .as_str()
            .is_some_and(|logo| logo.ends_with("/movie-logo.png"))
    );
    // The match has no overview, so only the plot is a stand-in
    assert_eq!(info["dvr_fallback"], json!(["plot"]));
    // A re-integration keeps the logo rather than looking it up again
    assert_eq!(
        http.sent()
            .iter()
            .filter(|request| request.url().contains("/movie/42?"))
            .count(),
        1
    );
    Ok(())
}

#[laravel::test]
async fn leaves_out_logos_that_cannot_be_fetched(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(Values::new()).await?;
    // Literal public addresses, so the private-network guard needs no DNS lookup
    let dead = "https://93.184.215.14/dead-provider-logo.jpg";
    let icon = "https://93.184.215.15/station-logo.png";
    // The cached logos outlive a run, and a cached copy isn't fetched again
    for logo in [dead, icon] {
        app::media::logo_cache::clear_by_source_key(&app::media::logo_cache::source_key_for_url(logo));
    }
    let http = client::fake()
        .with(dead, 403)
        .with(
            icon,
            client::response()
                .header("Content-Type", "text/html")
                .body(PNG.to_vec()),
        )
        .prevent_stray_requests();
    let source_epg: i64 = db::table("epgs")
        .insert_get_id(Values::new().set("name", "Guide").set("user_id", fixture.user_id), "id")
        .await?;
    let epg_id: i64 = db::table("epg_channels")
        .insert_get_id(
            Values::new()
                .set("name", "Station")
                .set("channel_id", "station")
                .set("user_id", fixture.user_id)
                .set("epg_id", source_epg)
                .set("icon", icon),
            "id",
        )
        .await?;
    db::table("channels")
        .filter(col("id").eq(fixture.channel_id))
        .update(Values::new().set("logo_internal", dead).set("epg_channel_id", epg_id))
        .await?;

    // The dead logo is passed over for the EPG icon, which is cached under its sniffed type
    let id = fixture.recording("Fairfield vs. Seton Hall", |values| values).await?;
    fixture.integrate(id).await?;
    let info = fixture.movie(id).await?.expect("a VOD channel").info.expect("info");
    assert_eq!(info["clearlogo"], icon);
    assert_eq!(
        info["movie_image"],
        app::dvr::artwork::url(app::dvr::artwork::POSTER, icon).as_str()
    );
    http.assert_sent_count(2);

    // Only the dead logo: the art is still generated, without a title logo
    db::table("channels")
        .filter(col("id").eq(fixture.channel_id))
        .update(Values::new().set("epg_channel_id", None::<i64>))
        .await?;
    let id = fixture.recording("Another Movie", |values| values).await?;
    fixture.integrate(id).await?;
    let info = fixture.movie(id).await?.expect("a VOD channel").info.expect("info");
    assert!(info.get("clearlogo").is_none());
    assert!(
        info["movie_image"]
            .as_str()
            .is_some_and(|image| image.contains("/dvr/artwork/poster/"))
    );
    assert!(
        !info["dvr_fallback"]
            .as_array()
            .expect("stand-ins")
            .contains(&json!("clearlogo"))
    );

    // Local logos are used as they are
    db::table("channels")
        .filter(col("id").eq(fixture.channel_id))
        .update(Values::new().set("logo", "storage/logos/uploaded.png"))
        .await?;
    let id = fixture.recording("Local Movie", |values| values).await?;
    fixture.integrate(id).await?;
    assert_eq!(
        fixture.movie(id).await?.expect("a VOD channel").logo.as_deref(),
        Some("storage/logos/uploaded.png")
    );
    Ok(())
}

#[laravel::test]
async fn skips_recordings_it_cannot_file(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(Values::new()).await?;
    let _http = with_logo(client::fake()).prevent_stray_requests();
    let id = fixture.recording("Orphan", |values| values).await?;
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    Integration::new(&settings, &timezone)
        .integrate(&fixture.row(id).await?, None)
        .await?;
    assert!(fixture.movie(id).await?.is_none());

    // A custom playlist's setting with a channel from no playlist
    db::table("dvr_settings")
        .filter(col("id").eq(fixture.setting_id))
        .update(Values::new().set("playlist_id", None::<i64>))
        .await?;
    db::table("channels")
        .filter(col("id").eq(fixture.channel_id))
        .update(Values::new().set("playlist_id", None::<i64>))
        .await?;
    fixture.integrate(id).await?;
    assert!(fixture.movie(id).await?.is_none());
    let _ = library::stream_url;
    Ok(())
}

// The jobs

#[laravel::test]
async fn enriches_then_writes_nfos_and_integrates(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let _broadcasts = broadcast::fake();
    let _http = with_logo(no_matches());
    let fixture = Fixture::new(tmdb_setting().set("generate_nfo_files", true)).await?;
    let id = fixture.recording(&unique("Some Show"), |values| values).await?;
    app.job(EnrichDvrMetadata { recording_id: id }).await.assert_succeeded();
    let nfos: Vec<i64> = queue
        .pushed::<GenerateDvrNfo>()
        .iter()
        .map(|push| push.job().recording_id)
        .collect();
    assert_eq!(nfos, vec![id]);
    let integrations = queue.pushed::<IntegrateDvrRecordingToVod>();
    assert_eq!(integrations.len(), 1);
    assert_eq!(integrations[0].job().recording_id, id);
    assert!(integrations[0].queue().ends_with("-dvr"));

    // No NFOs when the setting doesn't write them
    db::table("dvr_settings")
        .filter(col("id").eq(fixture.setting_id))
        .update(Values::new().set("generate_nfo_files", false))
        .await?;
    let id = fixture.recording(&unique("Some Show"), |values| values).await?;
    app.job(EnrichDvrMetadata { recording_id: id }).await.assert_succeeded();
    assert_eq!(queue.pushed::<GenerateDvrNfo>().len(), 1);

    app.job(EnrichDvrMetadata { recording_id: 0 }).await.assert_failed();
    Ok(())
}

#[laravel::test]
async fn integrates_then_clears_the_step(app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let fixture = Fixture::new(Values::new()).await?;
    let _http = with_logo(client::fake()).prevent_stray_requests();
    let id = fixture
        .recording("Inception", |values| {
            values.set("post_processing_step", "Queuing VOD integration")
        })
        .await?;
    app.job(IntegrateDvrRecordingToVod { recording_id: id })
        .await
        .assert_succeeded();
    assert!(fixture.movie(id).await?.is_some());
    let step: Option<String> = db::table("dvr_recordings")
        .filter(col("id").eq(id))
        .value("post_processing_step")
        .await?;
    assert_eq!(step, None);

    app.job(IntegrateDvrRecordingToVod { recording_id: 0 })
        .await
        .assert_failed();
    Ok(())
}

#[laravel::test]
async fn lists_channel_logos_in_the_order_the_app_shows_them(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(Values::new()).await?;
    let source_epg: i64 = db::table("epgs")
        .insert_get_id(Values::new().set("name", "Guide").set("user_id", fixture.user_id), "id")
        .await?;
    let epg_channel: i64 = db::table("epg_channels")
        .insert_get_id(
            Values::new()
                .set("name", "Station")
                .set("channel_id", "station")
                .set("user_id", fixture.user_id)
                .set("epg_id", source_epg)
                .set("icon", "https://epg.example.com/icon.png"),
            "id",
        )
        .await?;
    let update = async |values: Values| -> laravel::Result<Vec<String>> {
        db::table("channels")
            .filter(col("id").eq(fixture.channel_id))
            .update(values)
            .await?;
        let channel = Channel::query().find(fixture.channel_id).await?.expect("the channel");
        logos::channel_logo_candidates(&channel).await
    };

    let provider = "https://provider.example.com/logo.png";
    let icon = "https://epg.example.com/icon.png";
    let candidates = update(
        Values::new()
            .set("logo_internal", provider)
            .set("logo_type", "epg")
            .set("epg_channel_id", epg_channel),
    )
    .await?;
    assert_eq!(candidates, [icon, provider]);
    let candidates = update(Values::new().set("logo_type", "channel")).await?;
    assert_eq!(candidates, [provider, icon]);
    let candidates = update(Values::new().set("logo", "https://custom.example.com/override.png")).await?;
    assert_eq!(candidates, ["https://custom.example.com/override.png", provider, icon]);
    Ok(())
}

/// The migration that takes a show's TMDB id off the episodes recorded before #2000.
#[laravel::test]
async fn an_upgrade_clears_the_shows_id_from_recorded_episodes(app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(Values::new()).await?;
    let _http = no_matches().prevent_stray_requests();
    let show = json!({"id": 1396, "type": "tv", "name": "Show", "poster_url": "https://tmdb.test/p.jpg"});
    // PostgreSQL can't read `json` with a NUL or half a surrogate pair, but can with a whole one
    let unreadable =
        |escape: &str| format!(r#"{{"tmdb": {{"id": 1396, "name": "{escape}"}}, "tmdb_episode": {{"id": 9}}}}"#);
    let cases = [
        (json!({"tmdb": show}).to_string(), None, 1396, Value::Null),
        (
            json!({"tmdb": show, "tmdb_episode": {"id": 62085}}).to_string(),
            None,
            1396,
            json!(62085),
        ),
        (json!({"tmdb": show}).to_string(), Some(555), 1396, json!(555)),
        (json!({"tmdb": show}).to_string(), None, 62085, json!(62085)),
        (unreadable(r"\ud83d\ude00"), None, 1396, json!(9)),
        (unreadable(r"\ud83d"), None, 1396, Value::Null),
        (unreadable(r"\ude00"), None, 1396, Value::Null),
        (unreadable(r"\u0000"), None, 1396, Value::Null),
    ];
    let mut episodes = Vec::new();
    for (number, (metadata, matched, stored, expected)) in (1_i16..).zip(cases) {
        let id = fixture
            .recording("Show", |values| {
                values
                    .set("season", 1_i16)
                    .set("episode", number)
                    .set("metadata", json_column(&json!({"tmdb": show})))
            })
            .await?;
        fixture.integrate(id).await?;
        db::table("dvr_recordings")
            .filter(col("id").eq(id))
            .update(Values::new().set("metadata", db::raw!("{metadata}::json")))
            .await?;
        let episode = fixture.episodes(id).await?[0].id;
        db::table("episodes")
            .filter(col("id").eq(episode))
            .update(
                Values::new()
                    .set("tmdb_id", matched)
                    .set("info", laravel::db::Json(json!({"plot": "Kept", "tmdb_id": stored}))),
            )
            .await?;
        episodes.push((episode, expected));
    }

    db::table("migrations")
        .filter(col("migration").eq("2026_12_29_180000_clear_show_tmdb_ids_from_dvr_episodes"))
        .delete()
        .await?;
    app.command("migrate --force").await.assert_successful();

    for (episode, expected) in episodes {
        let info: Option<Value> = db::table("episodes")
            .filter(col("id").eq(episode))
            .value("info")
            .await?;
        assert_eq!(info, Some(json!({"plot": "Kept", "tmdb_id": expected})));
    }
    Ok(())
}
