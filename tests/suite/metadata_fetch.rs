//! The VOD and series metadata fetches (`vod_metadata::fetch()` and `series_metadata::sync()`)
//! against a faked Xtream provider: what `get_vod_info` and `get_series_info` write, what a
//! later fetch keeps or removes, and what a failed or rate-limited one leaves alone. The runs
//! around them are `metadata_runs`', and the episodes' ids `series_episodes`'.

use app::media::{series_metadata, vod_metadata};
use laravel::db::{self, AssertSqlSafe, Json, Values, col};
use laravel::http::client::{self, Request};
use laravel::testing::prelude::*;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

struct Source {
    user_id: i64,
    playlist_id: i64,
    category_id: i64,
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn source() -> laravel::Result<Source> {
    let user_id = insert(
        "users",
        Values::new()
            .set("name", "owner")
            .set("email", "owner@example.test")
            .set("password", "secret"),
    )
    .await?;
    let playlist_id = playlist(user_id).await?;
    let category_id = insert(
        "categories",
        Values::new()
            .set("name", "Drama")
            .set("name_internal", "Drama")
            .set("user_id", user_id)
            .set("playlist_id", playlist_id),
    )
    .await?;
    Ok(Source {
        user_id,
        playlist_id,
        category_id,
    })
}

async fn playlist(user_id: i64) -> laravel::Result<i64> {
    insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", user_id),
    )
    .await
}

/// `base` with the keys of `changes` over it.
fn with(mut base: Value, changes: Value) -> Value {
    for (key, value) in changes.as_object().expect("an object") {
        base[key] = value.clone();
    }
    base
}

fn xtream(changes: Value) -> Value {
    with(
        json!({
            "server": "http://provider.test", "username": "user", "password": "pass", "user_agent": "Test",
            "retry_limit": 1, "reach_private": true,
        }),
        changes,
    )
}

/// The provider's answer for the title a URL asks for, by its id: JSON, or a `fail` of
/// `[status, body]`. A feed under a server's name answers that server alone.
fn answer(feed: &Value, request: &Request) -> client::FakeResponse {
    let url: &str = request.url();
    let host = url.split('/').nth(2).unwrap_or_default();
    let id = url.rsplit('=').next().unwrap_or_default();
    let title = &feed.get(host).unwrap_or(feed)[id];
    if let Some(failure) = title.get("fail") {
        return client::response()
            .status(u16::try_from(failure[0].as_u64().expect("a status")).expect("a status"))
            .body(failure[1].as_str().expect("a body").to_owned());
    }
    if title.is_null() {
        return client::response().status(404);
    }
    client::response().json(title.clone())
}

/// The titles requested, as `host:id`.
fn requested(http: &client::HttpFake) -> Vec<String> {
    http.sent()
        .iter()
        .map(|request| {
            let url: &str = request.url();
            let host = url.split('/').nth(2).unwrap_or_default();
            format!(
                "{}:{}",
                host.trim_end_matches(".test"),
                url.rsplit('=').next().unwrap_or_default()
            )
        })
        .collect()
}

impl Source {
    /// A movie, with `values` over its own.
    async fn movie(&self, source_id: &str, values: Values) -> laravel::Result<i64> {
        let id = insert(
            "channels",
            Values::new()
                .set("title", format!("Movie {source_id}"))
                .set("user_id", self.user_id)
                .set("playlist_id", self.playlist_id)
                .set("source_id", source_id)
                .set("is_vod", true),
        )
        .await?;
        set("channels", "id", id, values.set("new", true)).await?;
        Ok(id)
    }

    /// An enabled series, with `values` over its own.
    async fn series(&self, source_id: i64, values: Values) -> laravel::Result<i64> {
        let id = insert(
            "series",
            Values::new()
                .set("name", format!("Show {source_id}"))
                .set("import_batch_no", "import")
                .set("user_id", self.user_id)
                .set("playlist_id", self.playlist_id)
                .set("category_id", self.category_id)
                .set("source_series_id", source_id)
                .set("enabled", true),
        )
        .await?;
        set("series", "id", id, values.set("new", true)).await?;
        Ok(id)
    }

    /// A fetch of `chunks`, one chunk at a time, with the titles it requested.
    async fn fetch_vod(
        &self,
        chunks: Value,
        feed: &Value,
        changes: Value,
    ) -> laravel::Result<(vod_metadata::Outcome, Vec<String>)> {
        let options = with(
            json!({"playlist_id": self.playlist_id, "chunks": chunks, "xtream": xtream(json!({})), "batch_concurrency": 1}),
            changes,
        );
        let options: vod_metadata::Options = serde_json::from_value(options)?;
        let feed = feed.clone();
        let http = client::fake().with("*", move |request: &Request| answer(&feed, request));
        let outcome = vod_metadata::fetch(&options, &TimeZone::UTC).await?;
        Ok((outcome, requested(&http)))
    }

    async fn fetch_series(
        &self,
        feed: &Value,
        changes: Value,
    ) -> laravel::Result<(series_metadata::Outcome, Vec<String>)> {
        let options = with(
            json!({"playlist_id": self.playlist_id, "user_id": self.user_id, "total": 100, "xtream": xtream(json!({}))}),
            changes,
        );
        let options: series_metadata::Options = serde_json::from_value(options)?;
        let feed = feed.clone();
        let http = client::fake().with("*", move |request: &Request| answer(&feed, request));
        let outcome = series_metadata::sync(&options, &TimeZone::UTC).await?;
        Ok((outcome, requested(&http)))
    }
}

async fn rows(table: &str) -> laravel::Result<Vec<Value>> {
    let rows: Vec<(i64, Json<Value>)> = db::table(table)
        .select([
            db::raw!("id").alias("id"),
            db::raw!(AssertSqlSafe(format!("to_jsonb({table})"))).alias("row"),
        ])
        .order_by(col("id").asc())
        .get()
        .await?;
    Ok(rows.into_iter().map(|(_, row)| row.0).collect())
}

/// Every row's values of `columns`, a list a row.
async fn table<const N: usize>(name: &str, columns: [&str; N]) -> laravel::Result<Value> {
    Ok(rows(name)
        .await?
        .iter()
        .map(|row| columns.map(|column| row[column].clone()).to_vec())
        .collect())
}

async fn row(table: &str, id: i64) -> laravel::Result<Value> {
    Ok(rows(table)
        .await?
        .into_iter()
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("no {id} in {table}")))
}

async fn set(table: &str, column: &str, value: i64, values: Values) -> laravel::Result<()> {
    assert_eq!(
        db::table(table).filter(col(column).eq(value)).update(values).await?,
        1,
        "{table}"
    );
    Ok(())
}

fn at(time: &'static str) -> db::Raw {
    db::raw!("{time}::timestamp")
}

// VOD

#[laravel::test]
async fn a_movie_takes_the_providers_info(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    let dated = source.movie("1", Values::new().set("year", "1999")).await?;
    let undated = source.movie("2", Values::new()).await?;
    let feed = json!({
        "1": {"info": {"plot": "One", "release_date": "2001-02-03"}, "movie_data": {"stream_id": 1}},
        "2": {"info": {"plot": "Two", "releasedate": "2004-05-06"}, "movie_data": {"stream_id": 2}},
    });

    let (outcome, requested) = source.fetch_vod(json!([[dated], [undated]]), &feed, json!({})).await?;

    assert_eq!(requested, ["provider:1", "provider:2"]);
    assert_eq!((outcome.attempted, outcome.failed, outcome.failed_chunks), (2, 0, 0));
    assert_eq!(
        table("channels", ["info", "movie_data"]).await?,
        json!([
            [{"plot": "One", "release_date": "2001-02-03"}, {"stream_id": 1}],
            [{"plot": "Two", "release_date": "2004-05-06", "releasedate": "2004-05-06"}, {"stream_id": 2}],
        ])
    );
    // The year the user's row has isn't the provider's to replace
    assert_eq!(
        outcome.release_dates,
        [(undated.to_string(), "2004-05-06".to_owned())].into()
    );
    for id in [dated, undated] {
        assert!(row("channels", id).await?["last_metadata_fetch"].is_string());
    }
    // The finish takes it to 100
    assert_eq!(row("playlists", source.playlist_id).await?["vod_progress"], json!(99));
    Ok(())
}

#[laravel::test]
async fn only_the_playlists_due_movies_are_requested(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    let fetched = source
        .movie("1", Values::new().set("last_metadata_fetch", at("2026-01-01 00:00:00")))
        .await?;
    let custom = source.movie("2", Values::new().set("is_custom", true)).await?;
    let live = source.movie("3", Values::new().set("is_vod", false)).await?;
    let clone = source
        .movie("4", Values::new().set("is_aio_failover_clone", true))
        .await?;
    let due = source.movie("5", Values::new()).await?;
    let elsewhere = Source {
        playlist_id: playlist(source.user_id).await?,
        ..source
    }
    .movie("6", Values::new())
    .await?;
    let feed: Value = (1..=6)
        .map(|id| (id.to_string(), json!({"info": {"plot": "New"}, "movie_data": {}})))
        .collect::<serde_json::Map<_, _>>()
        .into();
    let ids = json!([[fetched, custom, live, clone, due, elsewhere]]);

    let (outcome, requested) = source.fetch_vod(ids.clone(), &feed, json!({"items": true})).await?;
    assert_eq!(requested, ["provider:5"]);
    // One fetched before counts as done; a live channel has no movie to fetch
    assert_eq!(outcome.succeeded_ids, Some(vec![fetched, custom, due]));
    assert_eq!((outcome.attempted, outcome.failed), (4, 1));
    // Named movies leave the playlist's progress alone
    assert_eq!(row("playlists", source.playlist_id).await?["vod_progress"], json!(100));

    let (_, requested) = source
        .fetch_vod(ids, &feed, json!({"items": true, "refresh": true}))
        .await?;
    assert_eq!(requested, ["provider:1", "provider:5"]);
    Ok(())
}

#[laravel::test]
async fn a_movie_keeps_what_tmdb_added(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    let id = source
        .movie(
            "1",
            Values::new().set(
                "info",
                json!({
                    "plot": "TMDB's plot", "director": "TMDB's director", "genre": "TMDB's genre",
                    "cast_list": [{"name": "Ann"}], "related_tmdb": [5],
                }),
            ),
        )
        .await?;
    let feed = json!({"1": {
        "info": {"plot": "", "director": "Provider's director", "genre": "Provider's genre"},
        "movie_data": {},
    }});
    let kept = json!({
        "plot": "TMDB's plot", "director": "Provider's director", "genre": "Provider's genre",
        "cast_list": [{"name": "Ann"}], "related_tmdb": [5],
    });

    source
        .fetch_vod(json!([[id]]), &feed, json!({"refresh": true, "prefer_tmdb": true}))
        .await?;
    assert_eq!(
        row("channels", id).await?["info"],
        with(kept.clone(), json!({"director": "TMDB's director"}))
    );

    source.fetch_vod(json!([[id]]), &feed, json!({"refresh": true})).await?;
    assert_eq!(row("channels", id).await?["info"], kept);
    Ok(())
}

#[laravel::test]
async fn an_answer_without_a_movie_fails_and_changes_nothing(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    let mut ids = Vec::new();
    for id in 1..=7 {
        ids.push(
            source
                .movie(&id.to_string(), Values::new().set("info", json!({"plot": "Kept"})))
                .await?,
        );
    }
    let feed = json!({
        "1": {"fail": [500, "down"]},
        "2": {"fail": [200, "<html>Maintenance</html>"]},
        "3": [],
        "4": {"info": [], "movie_data": []},
        "5": {"info": "none", "movie_data": {"stream_id": 5}},
        "6": "error",
        // The movie without its extended info is an answer
        "7": {"info": [], "movie_data": {"stream_id": 7}},
    });

    let (outcome, _) = source.fetch_vod(json!([ids]), &feed, json!({"items": true})).await?;

    assert_eq!((outcome.attempted, outcome.failed), (7, 6));
    assert_eq!(outcome.succeeded_ids, Some(vec![ids[6]]));
    for id in &ids[..6] {
        let movie = row("channels", *id).await?;
        assert_eq!(movie["info"], json!({"plot": "Kept"}), "{}", movie["source_id"]);
        assert!(movie["last_metadata_fetch"].is_null(), "{}", movie["source_id"]);
    }
    assert_eq!(row("channels", ids[6]).await?["movie_data"], json!({"stream_id": 7}));
    Ok(())
}

#[laravel::test]
async fn a_rate_limit_stops_the_vod_fetch(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    let mut ids = Vec::new();
    for id in 1..=4 {
        ids.push(source.movie(&id.to_string(), Values::new()).await?);
    }
    let chunks = json!([[ids[0], ids[1], ids[2]], [ids[3]]]);
    let movie = json!({"info": {"plot": "New"}, "movie_data": {}});
    let feed = json!({"1": movie, "2": {"fail": [429, ""]}, "3": movie, "4": movie});

    let (outcome, requested) = source.fetch_vod(chunks.clone(), &feed, json!({})).await?;
    assert_eq!(requested, ["provider:1", "provider:2"]);
    assert!(outcome.cooldown_started);
    assert_eq!(
        (outcome.attempted, outcome.failed_chunks, outcome.total_chunks),
        (1, 1, 2)
    );

    // An account already cooling down isn't asked again, nor its cooldown restarted
    let (outcome, requested) = source
        .fetch_vod(chunks, &feed, json!({"rate_limited": true, "refresh": true}))
        .await?;
    assert_eq!((requested.len(), outcome.cooldown_started), (0, false));
    Ok(())
}

#[laravel::test]
async fn a_fallback_url_that_answers_takes_over(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    let first = source.movie("1", Values::new()).await?;
    let second = source.movie("2", Values::new()).await?;
    let movie = json!({"info": {"plot": "New"}, "movie_data": {}});
    let down = json!({"fail": [500, ""]});
    let feed = json!({
        "provider.test": {"1": down, "2": down},
        "second.test": {"1": down, "2": down},
        "third.test": {"1": movie, "2": movie},
    });
    let fallbacks = xtream(json!({"fallback_urls": ["http://second.test/", "http://third.test/"]}));

    let (outcome, requested) = source
        .fetch_vod(json!([[first, second]]), &feed, json!({"xtream": fallbacks}))
        .await?;

    assert_eq!(requested, ["provider:1", "second:1", "third:1", "third:2"]);
    assert_eq!(outcome.failed, 0);
    assert_eq!(outcome.promoted_url.as_deref(), Some("http://third.test"));
    Ok(())
}

#[laravel::test]
async fn a_failed_request_is_tried_again(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    let id = source.movie("1", Values::new()).await?;
    let options: vod_metadata::Options = serde_json::from_value(json!({
        "playlist_id": source.playlist_id, "chunks": [[id]], "xtream": xtream(json!({"retry_limit": 2})),
    }))?;
    let tries = std::sync::atomic::AtomicUsize::new(0);
    let http = client::fake().with("*", move |_: &Request| {
        match tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
            0 => client::response().status(502),
            _ => client::response().json(json!({"info": {"plot": "New"}, "movie_data": {}})),
        }
    });

    let outcome = vod_metadata::fetch(&options, &TimeZone::UTC).await?;

    assert_eq!((http.sent().len(), outcome.failed), (2, 0));
    Ok(())
}

// Series

fn episode(id: i64, number: i64, title: &str) -> Value {
    json!({"id": id.to_string(), "episode_num": number, "title": title, "container_extension": "mkv", "added": "1700"})
}

/// Two seasons of two episodes and one.
fn show() -> Value {
    json!({
        "info": {"name": "Show", "plot": "A plot", "last_modified": "1700000000"},
        "seasons": [
            {"id": 71, "season_number": 1, "name": "One", "episode_count": 2, "cover": "one.jpg", "plot": "Season's plot"},
            {"id": 72, "season_number": 2, "name": "Two", "episode_count": 1, "cover": "two.jpg"},
        ],
        "episodes": {
            "1": [
                with(episode(11, 1, "Show - S01E01 - Pilot"), json!({"info": {"plot": "First", "duration_secs": 60}})),
                episode(12, 2, "Second"),
            ],
            "2": [episode(21, 1, "Return")],
        },
    })
}

/// The episodes' provider ids.
async fn episodes() -> laravel::Result<Vec<i64>> {
    db::table("episodes")
        .order_by(col("source_episode_id").asc())
        .pluck::<i64>("source_episode_id")
        .await
}

#[laravel::test]
async fn a_series_takes_its_seasons_and_episodes(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    let id = source.series(7, Values::new()).await?;
    let mut feed = show();
    // One without a title is named after its number
    feed["episodes"]["2"][0]
        .as_object_mut()
        .expect("an episode")
        .remove("title");

    let (outcome, requested) = source.fetch_series(&json!({"7": feed}), json!({})).await?;

    assert_eq!(requested, ["provider:7"]);
    assert_eq!((outcome.processed, outcome.failed), (1, 0));
    assert_eq!(
        table(
            "seasons",
            [
                "season_number",
                "name",
                "source_season_id",
                "episode_count",
                "cover",
                "category_id",
                "series_id"
            ]
        )
        .await?,
        json!([
            [1, "One", 71, 2, "one.jpg", source.category_id, id],
            [2, "Two", 72, 1, "two.jpg", source.category_id, id],
        ])
    );
    let seasons = table("seasons", ["id"]).await?;
    let url = |id: i64| format!("http://provider.test/series/user/pass/{id}.mkv");
    assert_eq!(
        table(
            "episodes",
            [
                "source_episode_id",
                "title",
                "season",
                "season_id",
                "episode_num",
                "url",
                "added",
                "enabled"
            ]
        )
        .await?,
        json!([
            [11, "Pilot", 1, seasons[0][0], 1, url(11), "1700", true],
            [12, "Second", 1, seasons[0][0], 2, url(12), "1700", true],
            [21, "Episode 1", 2, seasons[1][0], 1, url(21), "1700", true],
        ])
    );
    // An episode without a plot takes its season's
    let info = table("episodes", ["info"]).await?;
    assert_eq!(
        (&info[0][0]["plot"], &info[0][0]["duration_secs"]),
        (&json!("First"), &json!(60))
    );
    assert_eq!(info[1][0]["plot"], "Season's plot");
    let series = row("series", id).await?;
    assert_eq!(series["metadata"], show()["info"]);
    assert_eq!(series["last_modified"], "2023-11-14T22:13:20");
    assert!(series["last_metadata_fetch"].is_string());
    // Its own columns are the import's, until a refresh
    assert_eq!((&series["name"], &series["plot"]), (&json!("Show 7"), &Value::Null));
    Ok(())
}

#[laravel::test]
async fn a_later_fetch_removes_the_episodes_no_longer_listed(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    source.series(7, Values::new()).await?;
    source.series(8, Values::new()).await?;
    let mut other = show();
    for (season, episode) in [("1", 0), ("1", 1), ("2", 0)] {
        let id = &mut other["episodes"][season][episode]["id"];
        *id = json!(format!("8{}", id.as_str().expect("an id")));
    }
    source
        .fetch_series(&json!({"7": show(), "8": other}), json!({}))
        .await?;
    let before = rows("episodes").await?;
    set("episodes", "source_episode_id", 11, Values::new().set("enabled", false)).await?;

    let mut changed = show();
    changed["episodes"]["1"] = json!([episode(11, 1, "Renamed"), episode(13, 3, "Third")]);
    source
        .fetch_series(
            &json!({"7": changed, "8": {"fail": [500, ""]}}),
            json!({"overwrite_existing": true, "abort_on_failure": false}),
        )
        .await?;
    assert_eq!(episodes().await?, [11, 13, 21, 811, 812, 821]);
    let renamed = &rows("episodes").await?[0];
    // The same row, still switched off
    assert_eq!(
        (&renamed["id"], &renamed["title"], &renamed["enabled"]),
        (&before[0]["id"], &json!("Renamed"), &json!(false))
    );

    // An emptied season goes with its episodes; one that isn't listed at all stays
    changed["episodes"] = json!({"1": []});
    source
        .fetch_series(&json!({"7": changed, "8": other}), json!({"overwrite_existing": true}))
        .await?;
    assert_eq!(episodes().await?, [21, 811, 812, 821]);
    assert_eq!(table("seasons", ["season_number"]).await?, json!([[2], [1], [2]]));
    Ok(())
}

#[laravel::test]
async fn an_answer_without_a_series_removes_nothing(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    let id = source.series(7, Values::new()).await?;
    source.fetch_series(&json!({"7": show()}), json!({})).await?;
    let fetched = "2026-01-01T00:00:00";
    set(
        "series",
        "id",
        id,
        Values::new().set("last_metadata_fetch", at("2026-01-01 00:00:00")),
    )
    .await?;

    let episodes_of = |episodes: Value| with(show(), json!({"episodes": episodes}));
    for (name, feed) in [
        ("an error", json!({"fail": [500, "down"]})),
        ("a web page", json!({"fail": [200, "<html>Maintenance</html>"]})),
        ("a string", json!("error")),
        ("no episode list", episodes_of(json!("none"))),
        ("a season that isn't a list", episodes_of(json!({"1": "none"}))),
        ("an episode without an id", episodes_of(json!({"1": [{"title": "A"}]}))),
        (
            "an episode without a number",
            episodes_of(json!({"1": [{"id": "11", "title": "A", "container_extension": "mkv"}]})),
        ),
        ("a season without a number", episodes_of(json!({"Extras": []}))),
    ] {
        let (outcome, _) = source
            .fetch_series(
                &json!({"7": feed}),
                json!({"overwrite_existing": true, "abort_on_failure": false}),
            )
            .await?;
        assert_eq!((outcome.processed, outcome.failed), (1, 1), "{name}");
        assert_eq!(episodes().await?, [11, 12, 21], "{name}");
        // Not fetched, so the next run tries it again
        assert_eq!(row("series", id).await?["last_metadata_fetch"], fetched, "{name}");
    }

    // An answer without episodes is one, but they stay
    let feed = json!({"info": {"plot": "New"}, "seasons": [], "episodes": []});
    let (outcome, _) = source
        .fetch_series(&json!({"7": feed}), json!({"overwrite_existing": true}))
        .await?;
    assert!(outcome.failed_series.is_none());
    assert_eq!(episodes().await?, [11, 12, 21]);
    assert_eq!(row("series", id).await?["metadata"], json!({"plot": "New"}));
    Ok(())
}

#[laravel::test]
async fn an_empty_answer_keeps_the_series_details(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    let id = source.series(7, Values::new()).await?;
    let next = source.series(8, Values::new()).await?;
    source
        .fetch_series(&json!({"7": show()}), json!({"series_ids": [id]}))
        .await?;
    let before = row("series", id).await?;

    let blank = json!({"name": null, "plot": "", "backdrop_path": []});
    for feed in [
        json!([]),
        json!({"info": [], "seasons": [], "episodes": []}),
        json!({"info": blank, "seasons": [], "episodes": {}}),
    ] {
        let titles = json!({"7": feed, "8": {"info": {"name": "Next"}, "episodes": []}});
        for changes in [json!({}), json!({"refresh": true})] {
            let run = with(json!({"overwrite_existing": true}), changes.clone());
            // A sync run goes on to the next series
            let (outcome, requested) = source.fetch_series(&titles, run.clone()).await?;
            assert_eq!(requested, ["provider:7", "provider:8"], "{feed}");
            assert_eq!((outcome.processed, outcome.failed), (2, 0), "{feed}");
            assert!(outcome.failed_series.is_none(), "{feed}");
            // Any other counts it as failed, and a series fetched by name didn't succeed
            let (outcome, _) = source
                .fetch_series(&titles, with(run, json!({"abort_on_failure": false})))
                .await?;
            assert_eq!((outcome.processed, outcome.failed), (2, 1), "{feed}");
            let named = with(changes, json!({"overwrite_existing": true, "series_ids": [id, next]}));
            let (outcome, _) = source.fetch_series(&titles, named).await?;
            assert_eq!(outcome.succeeded_ids, Some(vec![next]), "{feed}");
            assert_eq!(row("series", id).await?, before, "{feed}");
            assert_eq!(episodes().await?, [11, 12, 21], "{feed}");
        }
    }

    // Episodes without the details are saved, beside the details it has
    let mut listed = show();
    listed["episodes"]["2"] = json!([episode(21, 1, "Return"), episode(22, 2, "New")]);
    for info in [json!([]), blank] {
        listed["info"] = info;
        let (outcome, _) = source
            .fetch_series(&json!({"7": listed}), json!({"series_ids": [id], "refresh": true}))
            .await?;
        assert_eq!(outcome.succeeded_ids, Some(vec![id]));
        assert_eq!(episodes().await?, [11, 12, 21, 22]);
        let series = row("series", id).await?;
        assert_eq!(
            (&series["metadata"], &series["name"]),
            (&before["metadata"], &before["name"])
        );
    }
    Ok(())
}

#[laravel::test]
async fn local_edits_are_kept_only_when_asked(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    let id = source.series(7, Values::new()).await?;
    source.fetch_series(&json!({"7": show()}), json!({})).await?;
    set(
        "episodes",
        "source_episode_id",
        11,
        Values::new()
            .set("title", "My title")
            .set("info", json!({"plot": "My plot", "duration_secs": 1})),
    )
    .await?;
    set(
        "seasons",
        "season_number",
        1,
        Values::new().set("name", "My season").set("cover", "mine.jpg"),
    )
    .await?;
    set(
        "series",
        "id",
        id,
        Values::new().set("metadata", json!({"plot": "My series", "last_modified": "1"})),
    )
    .await?;
    let read = async || -> laravel::Result<Value> {
        let episode = rows("episodes").await?.remove(0);
        let season = rows("seasons").await?.remove(0);
        let metadata = row("series", id).await?["metadata"].clone();
        Ok(json!([
            [
                episode["title"],
                episode["info"]["plot"],
                episode["info"]["duration_secs"]
            ],
            [season["name"], season["cover"]],
            [metadata["plot"], metadata["last_modified"]],
        ]))
    };

    source
        .fetch_series(
            &json!({"7": show()}),
            json!({"overwrite_existing": true, "preserve_series_metadata": true}),
        )
        .await?;
    // The runtime and the change time are always the provider's
    assert_eq!(
        read().await?,
        json!([
            ["My title", "My plot", 60],
            ["My season", "mine.jpg"],
            ["My series", "1700000000"]
        ])
    );

    source
        .fetch_series(&json!({"7": show()}), json!({"overwrite_existing": true}))
        .await?;
    assert_eq!(
        read().await?,
        json!([["Pilot", "First", 60], ["One", "one.jpg"], ["A plot", "1700000000"]])
    );
    Ok(())
}

#[laravel::test]
async fn an_episode_tmdb_matched_keeps_what_the_provider_lacks(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    source.series(7, Values::new()).await?;
    source.fetch_series(&json!({"7": show()}), json!({})).await?;
    let filled = json!({"plot": "TMDB's", "rating": 8.5, "movie_image": "still.jpg"});
    for (episode, tmdb_id) in [(11, Some(900)), (12, None)] {
        set(
            "episodes",
            "source_episode_id",
            episode,
            Values::new().set("tmdb_id", tmdb_id).set("info", filled.clone()),
        )
        .await?;
    }

    source
        .fetch_series(&json!({"7": show()}), json!({"overwrite_existing": true}))
        .await?;

    let info = table("episodes", ["info"]).await?;
    let read = |index: usize| ["plot", "rating", "movie_image"].map(|key| info[index][0][key].clone());
    assert_eq!(read(0), [json!("First"), json!(8.5), json!("still.jpg")]);
    assert_eq!(read(1), [json!("Season's plot"), Value::Null, Value::Null]);
    Ok(())
}

#[laravel::test]
async fn only_the_playlists_due_series_are_requested(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    let mut feed = json!({});
    let mut series = std::collections::HashMap::new();
    for id in 1..=6 {
        series.insert(id, source.series(id, Values::new()).await?);
        feed[id.to_string()] = json!({"info": {"name": "Show"}, "episodes": {"1": [episode(id * 10, 1, "A")]}});
    }
    let elsewhere = Source {
        playlist_id: playlist(source.user_id).await?,
        ..source
    };
    elsewhere.series(9, Values::new()).await?;
    let (_, requested) = source.fetch_series(&feed, json!({})).await?;
    assert_eq!(requested.len(), 6);

    let fetched = |modified: &'static str| {
        Values::new()
            .set("last_metadata_fetch", at("2026-01-02 00:00:00"))
            .set("last_modified", at(modified))
    };
    // 1: nothing new. 2: changed since. 3: lost its episodes. 4: never fetched. 5: switched
    // off. 6: switched off, but another series' failover
    for (id, values) in [
        (1, fetched("2026-01-01 00:00:00")),
        (2, fetched("2026-01-03 00:00:00")),
        (3, fetched("2026-01-01 00:00:00")),
        (
            4,
            fetched("2026-01-01 00:00:00").set("last_metadata_fetch", db::raw!("null")),
        ),
        (5, fetched("2026-01-03 00:00:00").set("enabled", false)),
        (6, fetched("2026-01-03 00:00:00").set("enabled", false)),
    ] {
        set("series", "id", series[&id], values).await?;
    }
    db::table("episodes")
        .filter(col("series_id").eq(series[&3]))
        .delete()
        .await?;
    insert(
        "series_failovers",
        Values::new()
            .set("user_id", source.user_id)
            .set("series_id", series[&1])
            .set("series_failover_id", series[&6]),
    )
    .await?;

    let (outcome, requested) = source.fetch_series(&feed, json!({})).await?;
    assert_eq!(requested, ["provider:2", "provider:3", "provider:4", "provider:6"]);
    assert_eq!(outcome.processed, 4);

    let (_, requested) = source.fetch_series(&feed, json!({"overwrite_existing": true})).await?;
    assert_eq!(
        requested,
        ["provider:1", "provider:2", "provider:3", "provider:4", "provider:6"]
    );
    Ok(())
}

#[laravel::test]
async fn a_large_catalog_is_fetched_once_through(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    // More than a batch, whose series stay eligible after their fetch
    let mut feed = json!({});
    for id in 1..=105 {
        source.series(id, Values::new()).await?;
        feed[id.to_string()] = json!({"info": {"name": "Show"}, "episodes": []});
    }

    let (outcome, requested) = source.fetch_series(&feed, json!({"total": 105})).await?;

    assert_eq!((outcome.processed, requested.len()), (105, 105));
    Ok(())
}

#[laravel::test]
async fn a_failed_series_stops_only_a_sync_run(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    let mut ids = Vec::new();
    for id in 1..=3 {
        ids.push(source.series(id, Values::new()).await?);
    }
    let listed = json!({"info": {"name": "Show"}, "episodes": {}});
    let feed = json!({"1": listed, "2": {"fail": [500, ""]}, "3": listed});

    let (outcome, requested) = source.fetch_series(&feed, json!({})).await?;
    assert_eq!(requested, ["provider:1", "provider:2"]);
    let failed = outcome.failed_series.expect("the failed series");
    assert_eq!((failed.id, failed.name.as_str()), (ids[1], "Show 2"));

    let (outcome, requested) = source
        .fetch_series(&feed, json!({"overwrite_existing": true, "abort_on_failure": false}))
        .await?;
    assert_eq!(requested, ["provider:1", "provider:2", "provider:3"]);
    assert_eq!((outcome.processed, outcome.failed), (3, 1));
    assert!(outcome.failed_series.is_none());
    Ok(())
}

#[laravel::test]
async fn a_rate_limit_stops_the_series_fetch(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    let mut ids = Vec::new();
    for id in 1..=3 {
        ids.push(source.series(id, Values::new()).await?);
    }
    let listed = json!({"info": {"name": "Show"}, "episodes": {}});
    let feed = json!({"1": listed, "2": {"fail": [429, ""]}, "3": listed});

    // Even where a failed series would be passed over
    let (outcome, requested) = source.fetch_series(&feed, json!({"abort_on_failure": false})).await?;
    assert_eq!(requested, ["provider:1", "provider:2"]);
    assert!(outcome.rate_limited && outcome.cooldown_started);
    assert_eq!((outcome.processed, outcome.failed), (1, 0));

    let (outcome, requested) = source
        .fetch_series(&feed, json!({"overwrite_existing": true, "series_ids": ids}))
        .await?;
    assert_eq!(requested, ["provider:1", "provider:2"]);
    assert!(outcome.rate_limited);
    assert_eq!(outcome.succeeded_ids, Some(vec![ids[0]]));
    Ok(())
}

#[laravel::test]
async fn named_series_are_fetched_even_when_switched_off(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    let off = source.series(1, Values::new().set("enabled", false)).await?;
    let custom = source.series(2, Values::new().set("is_custom", true)).await?;
    let unlisted = source
        .series(3, Values::new().set("source_series_id", None::<i64>))
        .await?;
    let failing = source.series(4, Values::new()).await?;
    source.series(5, Values::new()).await?;
    let feed = json!({"1": show(), "2": show(), "4": {"fail": [500, ""]}, "5": show()});

    let named = json!({"series_ids": [failing, unlisted, custom, off, off]});
    let (outcome, requested) = source.fetch_series(&feed, named).await?;

    assert_eq!(requested, ["provider:1", "provider:4"]);
    assert_eq!(outcome.processed, 4);
    assert_eq!(outcome.succeeded_ids, Some(vec![off, custom, unlisted]));
    assert_eq!(outcome.fetched_ids, Some(vec![off]));
    assert!(outcome.failed_series.is_none());
    Ok(())
}

#[laravel::test]
async fn a_refresh_takes_the_providers_columns_too(_app: Application) -> laravel::Result<()> {
    let source = source().await?;
    let tmdb = json!({"cast_list": [{"name": "Ann"}], "related_tmdb": [5]});
    let id = source
        .series(
            7,
            Values::new()
                .set("plot", "TMDB's plot")
                .set("cast", "TMDB's cast")
                .set("genre", "Old genre")
                .set("metadata", tmdb.clone()),
        )
        .await?;
    let info = json!({
        "name": "New name", "plot": "", "cast": "Provider's cast", "genre": "Comedy",
        "releaseDate": "2020-01-02", "rating_5based": "4.5", "backdrop_path": ["one.jpg"],
    });
    let feed = json!({"7": with(show(), json!({"info": info}))});
    let columns = [
        "name",
        "plot",
        "cast",
        "genre",
        "release_date",
        "rating_5based",
        "backdrop_path",
    ];
    let read = async || -> laravel::Result<Value> { Ok(table("series", columns).await?[0].clone()) };

    source
        .fetch_series(&feed, json!({"refresh": true, "prefer_tmdb": true}))
        .await?;
    let kept = json!([
        "New name",
        "TMDB's plot",
        "TMDB's cast",
        "Comedy",
        "2020-01-02",
        4.5,
        ["one.jpg"]
    ]);
    assert_eq!(read().await?, kept);
    let metadata = row("series", id).await?["metadata"].clone();
    assert_eq!(metadata["cast_list"], tmdb["cast_list"]);

    source.fetch_series(&feed, json!({"refresh": true})).await?;
    // The provider's cast, but never a blank over TMDB's plot
    assert_eq!(read().await?, {
        let mut taken = kept;
        taken[2] = json!("Provider's cast");
        taken
    });
    Ok(())
}
