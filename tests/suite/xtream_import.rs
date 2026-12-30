//! An Xtream playlist import's stages, against a faked provider: the categories and streams
//! fetched and staged (`xtream::stage()`), the channel rows written (`chunks::import()`), the
//! series listings (`series::import()`) and the completion (`complete::complete()`). What the
//! editor does around them is `playlist_import`'s.

use app::playlist::import::chunks::{self, Finished};
use app::playlist::import::complete::{self, Outcome as Completion};
use app::playlist::import::series;
use app::playlist::import::xtream::{self, Deferred, Failure, Outcome};
use app::playlist::sync_reset;
use laravel::db::{self, AssertSqlSafe, Json, Values, col};
use laravel::http::client::{self, Request};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

struct Source {
    playlist_id: i64,
    user_id: i64,
    folder: tempfile::TempDir,
}

/// What a sync's staging handed on.
struct Synced {
    deferred: Deferred,
    previous_series_batch_no: Option<String>,
}

async fn source(values: Values) -> laravel::Result<Source> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    let playlist_id = db::table("playlists")
        .insert_get_id(
            values
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user_id)
                .set("xtream", true),
            "id",
        )
        .await?;
    Ok(Source {
        playlist_id,
        user_id,
        folder: tempfile::tempdir()?,
    })
}

/// `base` with the keys of `changes` over it.
fn with(mut base: Value, changes: Value) -> Value {
    for (key, value) in changes.as_object().expect("an object") {
        base[key] = value.clone();
    }
    base
}

/// The provider's answer to a request: `feed` holds each action's list (the streams of a
/// category when one is asked for), and in `raw` an action's own `[status, body]`.
fn answer(feed: &Value, request: &Request) -> client::FakeResponse {
    let url = request.url().to_string();
    let parameter = |name: &str| {
        url.split(['?', '&'])
            .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
            .unwrap_or_default()
            .to_owned()
    };
    let action = match parameter("action") {
        action if action.is_empty() => "user".to_owned(),
        action => action,
    };
    if let Some(raw) = feed["raw"].get(&action) {
        return client::response()
            .status(u16::try_from(raw[0].as_u64().expect("a status")).expect("a status"))
            .body(raw[1].as_str().expect("a body").to_owned());
    }
    if action == "user" {
        return client::response().json(json!({"user_info": {"status": "Active"}}));
    }
    let category = parameter("category_id");
    let items: Vec<Value> = feed[&action]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| category.is_empty() || item["category_id"] == category.as_str())
        .cloned()
        .collect();
    client::response().json(json!(items))
}

fn categories(list: &[(&str, &str)]) -> Value {
    list.iter()
        .map(|(id, name)| json!({"category_id": id, "category_name": name}))
        .collect()
}

fn stream(id: i64, name: &str, category: &str) -> Value {
    json!({"stream_id": id, "name": name, "category_id": category})
}

fn show(id: i64, name: &str, category: &str) -> Value {
    json!({"series_id": id, "name": name, "category_id": category})
}

impl Source {
    fn options(&self, batch: &str, changes: Value) -> xtream::Options {
        let options = json!({
            "playlist_id": self.playlist_id,
            "user_id": self.user_id,
            "batch_no": batch,
            "base_url": "http://203.0.113.10",
            "username": "user",
            "password": "pass",
            "import_options": ["live", "vod", "series"],
            "user_agent": "test",
            "folder": self.folder.path(),
        });
        serde_json::from_value(with(options, changes)).expect("the import's options")
    }

    async fn stage(&self, batch: &str, feed: &Value, changes: Value) -> (Result<Outcome, Failure>, Deferred) {
        let feed = feed.clone();
        let _http = client::fake().with("*", move |request: &Request| answer(&feed, request));
        xtream::stage(&self.options(batch, changes)).await
    }

    /// The import up to its completion: staged, then its channels and its series.
    async fn sync(&self, batch: &str, feed: &Value, changes: Value) -> laravel::Result<Synced> {
        let options = self.options(batch, changes.clone());
        let (outcome, deferred) = self.stage(batch, feed, changes).await;
        let Ok(Outcome::Staged {
            stage_file,
            live_chunks,
            vod_chunks,
            series_categories,
            previous_series_batch_no,
            ..
        }) = outcome
        else {
            panic!("not staged: {outcome:?}");
        };
        let finished = chunks::import(&chunks::Options {
            playlist_id: self.playlist_id,
            user_id: self.user_id,
            batch_no: batch.to_owned(),
            stage_file: stage_file.clone(),
            live_chunks,
            vod_chunks,
            auto_sort: options.auto_sort,
            can_merge_enabled: options.can_merge_enabled,
            epg_map_enabled: options.epg_map_enabled,
            probe_enabled: options.probe_enabled,
            timezone: options.timezone.clone(),
            queued_at: None,
        })
        .await?;
        assert!(matches!(finished, Finished::Imported { .. }));
        assert!(!stage_file.exists());
        if !series_categories.is_empty() {
            let imported = self.series(batch, feed, json!(series_categories)).await;
            assert!(matches!(imported, Ok(series::Finished::Imported { .. })));
        }
        Ok(Synced {
            deferred,
            previous_series_batch_no,
        })
    }

    async fn series(&self, batch: &str, feed: &Value, categories: Value) -> Result<series::Finished, series::Failed> {
        self.series_queued(batch, feed, categories, None).await
    }

    async fn series_queued(
        &self,
        batch: &str,
        feed: &Value,
        categories: Value,
        queued_at: Option<f64>,
    ) -> Result<series::Finished, series::Failed> {
        let feed = feed.clone();
        let _http = client::fake().with("*", move |request: &Request| answer(&feed, request));
        let options: series::Options = serde_json::from_value(json!({
            "playlist_id": self.playlist_id,
            "user_id": self.user_id,
            "batch_no": batch,
            "base_url": "http://203.0.113.10",
            "username": "user",
            "password": "pass",
            "user_agent": "test",
            "queued_at": queued_at,
            "categories": categories,
        }))
        .expect("the series options");
        series::import(&options).await
    }

    async fn complete(&self, batch: &str, changes: Value) -> laravel::Result<Completion> {
        let options = json!({
            "playlist_id": self.playlist_id,
            "user_id": self.user_id,
            "batch_no": batch,
            "started_at": app::support::app_time::instant().as_second() - 60,
            "running_series_import": true,
            "invalidate": {"enabled": false, "threshold": 100, "group_threshold": 10, "series_threshold": 100},
            "log_limit": 1000,
        });
        complete::complete(&serde_json::from_value(with(options, changes))?).await
    }

    /// Every row of a table in the playlist, by id.
    async fn rows(&self, table: &str) -> laravel::Result<Vec<Value>> {
        let rows: Vec<(i64, Json<Value>)> = db::table(table)
            .select([
                db::raw!("id").alias("id"),
                db::raw!(AssertSqlSafe(format!("to_jsonb({table})"))).alias("row"),
            ])
            .filter(col("playlist_id").eq(self.playlist_id))
            .order_by(col("id").asc())
            .get()
            .await?;
        Ok(rows.into_iter().map(|(_, row)| row.0).collect())
    }

    /// Those rows' values of `columns`, a list a row.
    async fn table<const N: usize>(&self, table: &str, columns: [&str; N]) -> laravel::Result<Value> {
        Ok(self
            .rows(table)
            .await?
            .iter()
            .map(|row| columns.map(|column| row[column].clone()).to_vec())
            .collect())
    }

    async fn set(&self, table: &str, name: &str, values: Values) -> laravel::Result<()> {
        let updated = db::table(table)
            .filter(col("playlist_id").eq(self.playlist_id) & col("name").eq(name))
            .update(values)
            .await?;
        assert_eq!(updated, 1, "{table} {name}");
        Ok(())
    }

    async fn playlist(&self, column: &str) -> laravel::Result<Value> {
        let row: Json<Value> = db::table("playlists")
            .filter(col("id").eq(self.playlist_id))
            .select([db::raw!("to_jsonb(playlists)").alias("row")])
            .value("row")
            .await?
            .or_abort(404)?;
        Ok(row.0[column].clone())
    }

    /// The rows so far as an earlier day's sync left them, so the next one's are the new ones.
    async fn yesterday(&self) -> laravel::Result<()> {
        for table in ["series", "categories"] {
            db::table(table)
                .filter(col("playlist_id").eq(self.playlist_id))
                .update(Values::new().set("created_at", laravel::time::Timestamp::UNIX_EPOCH))
                .await?;
        }
        Ok(())
    }

    /// The sync log's entries (type, content type, status, name), sorted.
    async fn log(&self) -> laravel::Result<Vec<[String; 4]>> {
        let mut entries: Vec<[String; 4]> = self
            .rows("playlist_sync_status_logs")
            .await?
            .iter()
            .map(|row| ["type", "content_type", "status", "name"].map(|key| row[key].as_str().unwrap().to_owned()))
            .collect();
        entries.sort();
        Ok(entries)
    }
}

// Staging and the channel rows

#[laravel::test]
async fn an_import_writes_the_providers_live_vod_and_series(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let feed = json!({
        "get_live_categories": categories(&[("1", "News"), ("2", "Sports")]),
        "get_live_streams": [
            {
                "num": "5.1", "name": "Harbor News", "stream_id": 101, "category_id": "1", "stream_type": "live",
                "stream_icon": "http://img.example.test/harbor news.png", "epg_channel_id": "harbor.us",
                "tv_archive": 1, "tv_archive_duration": "7",
            },
            {"num": 2, "name": "Coast Sports", "stream_id": 102, "category_id": "2", "epg_channel_id": null},
            // Nameless, so skipped
            {"num": 3, "name": null, "stream_id": 103, "category_id": "1"},
        ],
        "get_vod_categories": categories(&[("10", "Movies")]),
        "get_vod_streams": [
            {
                "num": 1, "name": "Orchard", "stream_id": 201, "category_id": "10", "container_extension": "mkv",
                "year": "2024", "rating": "7.5", "rating_5based": 3.75, "added": "1700000000",
            },
            {"num": 2, "name": "Meadow", "stream_id": 202, "category_id": "10"},
        ],
        "get_series_categories": categories(&[("20", "Drama"), ("21", "Comedy")]),
        "get_series": [
            {
                "series_id": 301, "name": " Long Road ", "category_id": "20", "num": 4, "plot": "A road.",
                "cover": "http://img.example.test/road.jpg", "genre": "Drama", "releaseDate": "2020-01-02",
                "cast": "A, B", "director": "C", "rating": "8", "rating_5based": "4",
                "backdrop_path": ["http://img.example.test/back.jpg"], "last_modified": "1700000000",
            },
            {"series_id": "302", "title": "Short Laugh", "category_id": "21"},
            // Neither can be told apart from another
            {"series_id": null, "name": "No ID", "category_id": "20"},
            {"series_id": 303, "name": " ", "category_id": "20"},
        ],
    });
    let changes = json!({
        "output": "m3u8",
        "enabled_live_groups": ["Sports"],
        "enable_vod_channels": true,
        "enabled_categories": ["Drama"],
        "probe_enabled": false,
        "timezone": "America/Denver",
    });
    let synced = source.sync("one", &feed, changes).await?;

    assert_eq!(
        source
            .table("channels", ["name", "title", "source_id", "url", "is_vod", "enabled"])
            .await?,
        json!([
            [
                "Harbor News",
                "Harbor News",
                "101",
                "http://203.0.113.10/live/user/pass/101.m3u8",
                false,
                false
            ],
            [
                "Coast Sports",
                "Coast Sports",
                "102",
                "http://203.0.113.10/live/user/pass/102.m3u8",
                false,
                true
            ],
            [
                "Orchard",
                "Orchard",
                "201",
                "http://203.0.113.10/movie/user/pass/201.mkv",
                true,
                true
            ],
            [
                "Meadow",
                "Meadow",
                "202",
                "http://203.0.113.10/movie/user/pass/202.mp4",
                true,
                true
            ],
        ])
    );
    // The EPG ID maps a live channel when the provider has one; the archive's days are hours
    assert_eq!(
        source
            .table(
                "channels",
                [
                    "stream_id",
                    "channel",
                    "channel_minor",
                    "logo_internal",
                    "catchup",
                    "shift",
                    "stream_type"
                ]
            )
            .await?,
        json!([
            [
                "harbor.us",
                5,
                1,
                "http://img.example.test/harbor%20news.png",
                "1",
                168,
                "live"
            ],
            ["102", 2, null, "", null, 0, null],
            ["201", 1, null, "", null, 0, null],
            ["202", 2, null, "", null, 0, null],
        ])
    );
    // When it was added is written in the app's timezone
    assert_eq!(
        source
            .table(
                "channels",
                [
                    "container_extension",
                    "year",
                    "rating",
                    "rating_5based",
                    "source_added_at"
                ]
            )
            .await?,
        json!([
            [null, null, null, null, null],
            [null, null, null, null, null],
            ["mkv", "2024", "7.5", 3.75, "2023-11-14T15:13:20"],
            ["mp4", null, null, null, null],
        ])
    );
    for channel in source.rows("channels").await? {
        assert_eq!(channel["import_batch_no"], "one");
        assert_eq!(channel["user_id"], source.user_id);
        assert_eq!(channel["new"], true);
        assert_eq!(channel["logo"], Value::Null);
        assert_eq!(channel["sort"], Value::Null);
        assert_eq!(channel["can_merge"], true);
        assert_eq!(channel["epg_map_enabled"], true);
        assert_eq!(channel["probe_enabled"], false);
    }

    assert_eq!(
        source
            .table(
                "groups",
                [
                    "name",
                    "name_internal",
                    "type",
                    "source_group_id",
                    "new",
                    "import_batch_no"
                ]
            )
            .await?,
        json!([
            ["News", "News", "live", 1, true, "one"],
            ["Sports", "Sports", "live", 2, true, "one"],
            ["Movies", "Movies", "vod", 10, true, "one"],
        ])
    );
    let groups = source.rows("groups").await?;
    let of_channels: Vec<Value> = source
        .rows("channels")
        .await?
        .iter()
        .map(|channel| json!([channel["group_id"], channel["group"], channel["group_internal"]]))
        .collect();
    let of_group = |index: usize| json!([groups[index]["id"], groups[index]["name"], groups[index]["name"]]);
    assert_eq!(of_channels, [of_group(0), of_group(1), of_group(2), of_group(2)]);
    assert_eq!(
        source
            .table("source_groups", ["name", "type", "source_group_id"])
            .await?,
        json!([["News", "live", 1], ["Sports", "live", 2], ["Movies", "vod", 10]])
    );

    assert_eq!(
        source
            .table(
                "series",
                [
                    "name",
                    "source_series_id",
                    "source_category_id",
                    "enabled",
                    "new",
                    "sort"
                ]
            )
            .await?,
        json!([
            ["Long Road", 301, 20, true, true, 4.0],
            ["Short Laugh", 302, 21, false, true, null],
        ])
    );
    let road = &source.rows("series").await?[0];
    for (column, value) in [
        ("cover", json!("http://img.example.test/road.jpg")),
        ("plot", json!("A road.")),
        ("genre", json!("Drama")),
        ("release_date", json!("2020-01-02")),
        ("cast", json!("A, B")),
        ("director", json!("C")),
        ("rating", json!("8")),
        ("rating_5based", json!(4.0)),
        ("backdrop_path", json!(["http://img.example.test/back.jpg"])),
        ("import_batch_no", json!("one")),
    ] {
        assert_eq!(road[column].as_f64(), value.as_f64(), "{column}");
        if !value.is_number() {
            assert_eq!(road[column], value, "{column}");
        }
    }
    assert_eq!(
        source
            .table("categories", ["name", "source_category_id", "import_batch_no"])
            .await?,
        json!([["Drama", 20, "one"], ["Comedy", 21, "one"]])
    );
    assert_eq!(source.playlist("series_progress").await?.as_f64(), Some(100.0));

    // For the editor's own steps
    assert!(synced.deferred.user_info.is_some());
    assert!(synced.deferred.renames.is_empty());
    assert_eq!(
        json!(synced.deferred.new_group_names),
        json!([["live", ["News", "Sports"]], ["vod", ["Movies"]]])
    );
    assert_eq!(synced.previous_series_batch_no, None);
    Ok(())
}

/// The next sync follows the provider without undoing what the user changed.
#[laravel::test]
async fn a_second_sync_updates_the_channels_and_keeps_the_users_edits(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let feed = |name: &str, extension: &str, vod: Value| {
        json!({
            "get_live_categories": categories(&[("1", "News")]),
            "get_live_streams": [stream(1, name, "1"), stream(2, "Inland News", "1")],
            "get_vod_categories": categories(&[("10", "Movies")]),
            "get_vod_streams": [with(
                json!({"stream_id": 1, "name": "Orchard", "category_id": "10", "container_extension": extension}),
                vod,
            )],
        })
    };
    let first = feed(
        "Harbor News",
        "mp4",
        json!({"year": "2023", "rating": "6", "added": 1_700_000_000}),
    );
    source.sync("one", &first, json!({"enable_channels": true})).await?;
    let ids = source.table("channels", ["id"]).await?;
    source
        .set(
            "channels",
            "Harbor News",
            Values::new()
                .set("enabled", false)
                .set("title_custom", "My News")
                .set("channel", 77)
                .set("sort", 5)
                .set("logo", "http://img.example.test/mine.png"),
        )
        .await?;

    // Without its year, and with a new rating
    let second = feed("Harbor News HD", "mkv", json!({"rating": "7", "added": 1_700_086_400}));
    source.sync("two", &second, json!({"enable_channels": true})).await?;
    assert_eq!(source.table("channels", ["id"]).await?, ids);
    assert_eq!(
        source
            .table(
                "channels",
                [
                    "name",
                    "title_custom",
                    "enabled",
                    "channel",
                    "sort",
                    "logo",
                    "new",
                    "import_batch_no"
                ]
            )
            .await?,
        json!([
            [
                "Harbor News HD",
                "My News",
                false,
                77,
                5.0,
                "http://img.example.test/mine.png",
                false,
                "two"
            ],
            ["Inland News", null, true, null, null, null, false, "two"],
            // The movie shares the live channel's stream ID and is still its own row
            ["Orchard", null, false, null, null, null, false, "two"],
        ])
    );
    let movie = &source.rows("channels").await?[2];
    assert_eq!(movie["url"], "http://203.0.113.10/movie/user/pass/1.mkv");
    assert_eq!(movie["year"], "2023");
    assert_eq!(movie["rating"], "7");
    assert_eq!(movie["source_added_at"], "2023-11-15T22:13:20");
    for group in source.rows("groups").await? {
        assert_eq!(group["new"], false);
    }

    let third = feed("Harbor News HD", "mkv", json!({"year": "2025"}));
    source.sync("three", &third, json!({})).await?;
    assert_eq!(source.rows("channels").await?[2]["year"], "2025");
    Ok(())
}

#[laravel::test]
async fn preserved_vod_metadata_isnt_overwritten(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new().set("preserve_vod_metadata", true)).await?;
    let feed = |name: &str, year: &str, rating: &str, added: i64| {
        json!({
            "get_vod_categories": categories(&[("10", "Movies")]),
            "get_vod_streams": [{
                "stream_id": 1, "name": name, "category_id": "10", "year": year, "rating": rating, "added": added,
            }],
        })
    };
    let vod = json!({"import_options": ["vod"]});
    let columns = ["name", "year", "rating", "source_added_at"];
    source
        .sync("one", &feed("Orchard", "2023", "6", 1_700_000_000), vod.clone())
        .await?;
    source
        .sync("two", &feed("The Orchard", "2024", "7", 1_700_086_400), vod)
        .await?;
    assert_eq!(
        source.table("channels", columns).await?,
        json!([["The Orchard", "2023", "6", "2023-11-14T22:13:20"]])
    );
    Ok(())
}

/// Rows are staged and written 50 at a time.
#[laravel::test]
async fn a_large_group_is_written_whole_and_in_order(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let streams: Vec<Value> = (1..=120).map(|id| stream(id, &format!("Channel {id}"), "1")).collect();
    let feed = json!({"get_live_categories": categories(&[("1", "News")]), "get_live_streams": streams});
    let live = json!({"import_options": ["live"], "auto_sort": true});
    let (outcome, _) = source.stage("zero", &feed, live.clone()).await;
    assert!(matches!(
        outcome,
        Ok(Outcome::Staged {
            live_chunks: 3,
            vod_chunks: 0,
            ..
        })
    ));

    source.sync("one", &feed, live).await?;
    let expected: Vec<Value> = (1..=120)
        .map(|id| json!([format!("Channel {id}"), f64::from(id)]))
        .collect();
    assert_eq!(source.table("channels", ["name", "sort"]).await?, json!(expected));
    Ok(())
}

/// Channel Auto Sort numbers every channel by its place in the provider's list, each sync.
#[laravel::test]
async fn auto_sort_follows_the_providers_order(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let feed = |streams: Value| {
        json!({
            "get_live_categories": categories(&[("1", "News"), ("2", "Sports")]),
            "get_live_streams": streams,
        })
    };
    let sorted = json!({"import_options": ["live"], "auto_sort": true});
    let (a, b, c) = (stream(1, "A", "1"), stream(2, "B", "2"), stream(3, "C", "1"));
    source.sync("one", &feed(json!([a, b, c])), sorted.clone()).await?;
    let sorts = async || source.table("channels", ["name", "sort"]).await;
    assert_eq!(sorts().await?, json!([["A", 1.0], ["C", 3.0], ["B", 2.0]]));
    source.sync("two", &feed(json!([c, b, a])), sorted).await?;
    assert_eq!(sorts().await?, json!([["A", 3.0], ["C", 1.0], ["B", 2.0]]));
    // Off, the order stays
    source
        .sync("three", &feed(json!([a, b, c])), json!({"import_options": ["live"]}))
        .await?;
    assert_eq!(sorts().await?, json!([["A", 3.0], ["C", 1.0], ["B", 2.0]]));
    Ok(())
}

#[laravel::test]
async fn url_rules_apply_to_stream_urls_in_order(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let feed = json!({
        "get_live_categories": categories(&[("1", "News")]),
        "get_live_streams": [stream(1, "A", "1")],
    });
    let rules = json!({
        "import_options": ["live"],
        "url_rules": [
            {"find": "http://203.0.113.10", "replace_with": "https://cdn.example.test"},
            {"find": "/live/(\\w+)/(\\w+)/", "replace_with": "/$2/$1/", "use_regex": true},
            // A pattern that doesn't compile leaves the URL alone
            {"find": "(", "replace_with": "x", "use_regex": true},
        ],
    });
    source.sync("one", &feed, rules).await?;
    assert_eq!(
        source.table("channels", ["url"]).await?,
        json!([["https://cdn.example.test/pass/user/1.ts"]])
    );
    Ok(())
}

// Which groups are imported

/// With "Preprocess" on and nothing picked yet, the import only lists the provider's groups.
#[laravel::test]
async fn preprocessing_only_discovers_the_groups(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let feed = json!({
        "get_live_categories": categories(&[("1", "News")]),
        "get_live_streams": [stream(1, "A", "1")],
        "get_vod_categories": categories(&[("10", "Movies")]),
        "get_vod_streams": [stream(2, "B", "10")],
        "get_series_categories": categories(&[("20", "Drama")]),
    });
    let (outcome, _) = source.stage("one", &feed, json!({"preprocess": true})).await;
    assert!(matches!(
        outcome,
        Ok(Outcome::Preprocessed {
            live_enabled: true,
            vod_enabled: true
        })
    ));
    assert_eq!(
        source.table("source_groups", ["name", "type"]).await?,
        json!([["News", "live"], ["Movies", "vod"]])
    );
    assert_eq!(source.table("source_categories", ["name"]).await?, json!([["Drama"]]));
    for table in ["channels", "groups", "categories"] {
        assert!(source.rows(table).await?.is_empty(), "{table}");
    }
    assert_eq!(std::fs::read_dir(source.folder.path())?.count(), 0);
    Ok(())
}

#[laravel::test]
async fn only_the_picked_groups_are_imported(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let feed = json!({
        "get_live_categories": categories(&[("1", "US News"), ("2", "US Sports"), ("3", "UK News"), ("4", "Kids")]),
        "get_live_streams": [
            stream(1, "A", "1"), stream(2, "B", "2"), stream(3, "C", "3"), stream(4, "D", "4"),
        ],
        "get_vod_categories": categories(&[("10", "Movies"), ("11", "Classics")]),
        "get_vod_streams": [stream(11, "E", "10"), stream(12, "F", "11")],
        "get_series_categories": categories(&[("20", "Drama"), ("21", "Comedy")]),
        "get_series": [show(21, "G", "20"), show(22, "H", "21")],
    });
    let picked = json!({
        "preprocess": true,
        "selected_groups": ["Kids"],
        "included_group_prefixes": ["US "],
        "selected_vod_groups": ["Classics"],
        "selected_categories": ["Comedy"],
    });
    source.sync("one", &feed, picked.clone()).await?;
    assert_eq!(
        source.table("channels", ["name"]).await?,
        json!([["A"], ["B"], ["D"], ["F"]])
    );
    assert_eq!(source.table("series", ["name"]).await?, json!([["H"]]));
    assert_eq!(source.table("categories", ["name"]).await?, json!([["Comedy"]]));
    // Every group is still offered to pick from
    assert_eq!(source.rows("source_groups").await?.len(), 6);
    assert_eq!(source.rows("source_categories").await?.len(), 2);

    // A prefix is a pattern with "use regex" on
    let regex = with(picked, json!({"use_regex": true, "included_group_prefixes": ["News$"]}));
    source.sync("two", &feed, regex).await?;
    let second: Vec<Value> = source
        .rows("channels")
        .await?
        .into_iter()
        .filter(|channel| channel["import_batch_no"] == "two" && channel["is_vod"] == false)
        .map(|channel| channel["name"].clone())
        .collect();
    assert_eq!(json!(second), json!(["A", "D", "C"]));
    Ok(())
}

/// "Import via category" asks for each picked category's streams on its own.
#[laravel::test]
async fn an_import_by_category_only_requests_the_picked_ones(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let feed = json!({
        "get_live_categories": categories(&[("1", "News"), ("2", "Sports"), ("3", "Kids")]),
        "get_live_streams": [stream(1, "A", "1"), stream(2, "B", "2"), stream(3, "C", "3")],
        "get_vod_categories": categories(&[("10", "Movies"), ("11", "Classics")]),
        "get_vod_streams": [stream(11, "D", "10"), stream(12, "E", "11")],
    });
    let changes = json!({
        "import_options": ["live", "vod"],
        "import_via_category": true,
        "preprocess": true,
        "selected_groups": ["News", "Kids"],
        "selected_vod_groups": ["Movies"],
    });
    let requested = {
        let feed = feed.clone();
        let http = client::fake().with("*", move |request: &Request| answer(&feed, request));
        let (outcome, _) = xtream::stage(&source.options("zero", changes.clone())).await;
        assert!(matches!(outcome, Ok(Outcome::Staged { .. })));
        let sent = http.sent();
        sent.iter()
            .filter_map(|request| {
                request
                    .url()
                    .to_string()
                    .split_once("_streams")
                    .map(|(_, rest)| rest.to_owned())
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(requested, ["&category_id=1", "&category_id=3", "&category_id=10"]);
    // Each category's download goes once it's read
    let left: Vec<_> = std::fs::read_dir(source.folder.path())?.collect::<Result<_, _>>()?;
    assert_eq!(left.len(), 1, "{left:?}");

    source.sync("one", &feed, changes).await?;
    assert_eq!(source.table("channels", ["name"]).await?, json!([["A"], ["C"], ["D"]]));
    Ok(())
}

// Groups the provider renames, moves and orders

#[laravel::test]
async fn a_renamed_group_keeps_its_row_and_the_users_name(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let feed = |news: &str, sports: &str, movies: &str| {
        json!({
            "get_live_categories": categories(&[("1", news), ("2", sports)]),
            "get_live_streams": [stream(1, "A", "1"), stream(2, "B", "2"), stream(3, "New", "1")],
            "get_vod_categories": categories(&[("1", movies)]),
            "get_vod_streams": [stream(4, "C", "1")],
        })
    };
    let picked = json!({
        "import_options": ["live", "vod"],
        "preprocess": true,
        "selected_groups": ["News", "Sports"],
        "selected_vod_groups": ["Movies"],
        // Picked by the name before the rename
        "enabled_live_groups": ["News"],
    });
    source
        .sync("one", &feed("News", "Sports", "Movies"), picked.clone())
        .await?;
    let ids = source.table("groups", ["id"]).await?;
    source
        .set("groups", "Sports", Values::new().set("name", "My Sports"))
        .await?;
    db::table("channels")
        .filter(col("playlist_id").eq(source.playlist_id) & col("name").eq("New"))
        .delete()
        .await?;

    let synced = source
        .sync("two", &feed("World News", "All Sports", "Movies"), picked)
        .await?;
    assert_eq!(source.table("groups", ["id"]).await?, ids);
    assert_eq!(
        source
            .table("groups", ["name", "name_internal", "source_group_id"])
            .await?,
        json!([
            ["World News", "World News", 1],
            ["My Sports", "All Sports", 2],
            ["Movies", "Movies", 1],
        ])
    );
    assert_eq!(
        source
            .table("channels", ["name", "group", "group_internal", "enabled"])
            .await?,
        json!([
            ["A", "World News", "World News", true],
            ["B", "Sports", "All Sports", false],
            ["C", "Movies", "Movies", false],
            ["New", "World News", "World News", true],
        ])
    );
    assert_eq!(
        source.table("source_groups", ["name", "type"]).await?,
        json!([["World News", "live"], ["All Sports", "live"], ["Movies", "vod"]])
    );
    // The selections, bouquets and aliases follow; a rename isn't a new group
    assert_eq!(
        json!(synced.deferred.import_prefs),
        json!({"selected_groups": ["World News", "All Sports"]})
    );
    assert_eq!(
        json!(synced.deferred.renames),
        json!([["live", [["News", "World News"], ["Sports", "All Sports"]]]])
    );
    assert_eq!(
        json!(synced.deferred.new_group_names),
        json!([["live", []], ["vod", []]])
    );
    Ok(())
}

#[laravel::test]
async fn source_groups_follow_the_providers_list(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let sync = async |batch: &str, live: Value| -> laravel::Result<Synced> {
        let feed = json!({"get_live_categories": live, "get_live_streams": [stream(1, "A", "1")]});
        source.sync(batch, &feed, json!({"import_options": ["live"]})).await
    };
    let listed = async || source.table("source_groups", ["name", "source_group_id"]).await;
    sync("one", categories(&[("1", "News"), ("2", "Sports"), ("3", "Kids")])).await?;
    let synced = sync("two", categories(&[("1", "News"), ("3", "Kids"), ("4", "Music")])).await?;
    assert_eq!(listed().await?, json!([["News", 1], ["Kids", 3], ["Music", 4]]));
    assert_eq!(json!(synced.deferred.new_group_names[0]), json!(["live", ["Music"]]));

    // A category renamed to the name of one just removed takes it
    sync("three", categories(&[("1", "News"), ("4", "Kids")])).await?;
    assert_eq!(listed().await?, json!([["News", 1], ["Kids", 4]]));

    // An empty list is taken for a provider's blip
    sync("four", json!([])).await?;
    assert_eq!(listed().await?, json!([["News", 1], ["Kids", 4]]));
    Ok(())
}

/// A channel follows the provider to another category, unless the user moved it.
#[laravel::test]
async fn channels_follow_the_provider_to_another_group(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let feed = |category: &str| {
        json!({
            "get_live_categories": categories(&[("1", "News"), ("2", "Sports")]),
            "get_live_streams": [stream(1, "Moves", category), stream(2, "Stays", category), stream(3, "Other", "1")],
            "get_vod_categories": categories(&[("10", "Movies"), ("11", "Classics")]),
            "get_vod_streams": [stream(1, "Film", if category == "1" { "10" } else { "11" }), stream(4, "Reel", "10")],
        })
    };
    source.sync("one", &feed("1"), json!({})).await?;
    let ids = source.table("channels", ["id"]).await?;
    let mine: i64 = db::table("groups")
        .insert_get_id(
            Values::new()
                .set("name", "Mine")
                .set("name_internal", "Mine")
                .set("type", "live")
                .set("custom", true)
                .set("user_id", source.user_id)
                .set("playlist_id", source.playlist_id),
            "id",
        )
        .await?;
    source
        .set(
            "channels",
            "Stays",
            Values::new().set("group_id", mine).set("group", "Mine"),
        )
        .await?;

    source.sync("two", &feed("2"), json!({})).await?;
    assert_eq!(source.table("channels", ["id"]).await?, ids);
    let groups = source.rows("groups").await?;
    let name_of = |id: &Value| {
        groups
            .iter()
            .find(|group| group["id"] == *id)
            .map(|group| group["name"].clone())
    };
    let placed: Vec<Value> = source
        .rows("channels")
        .await?
        .iter()
        .map(|channel| json!([channel["name"], channel["group"], name_of(&channel["group_id"])]))
        .collect();
    assert_eq!(
        json!(placed),
        json!([
            ["Moves", "Sports", "Sports"],
            ["Stays", "Mine", "Mine"],
            ["Other", "News", "News"],
            ["Film", "Classics", "Classics"],
            ["Reel", "Movies", "Movies"],
        ])
    );
    Ok(())
}

/// A stream listed in several categories is one channel, in the first that lists it.
#[laravel::test]
async fn a_stream_in_several_categories_stays_in_the_first(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let feed = |streams: Value| {
        json!({
            "get_live_categories": categories(&[("1", "News"), ("2", "Sports")]),
            "get_live_streams": streams,
        })
    };
    let live = json!({"import_options": ["live"]});
    let group = async || source.table("channels", ["name", "group", "import_batch_no"]).await;
    let (news, sports) = (stream(1, "A", "1"), stream(1, "A", "2"));
    source
        .sync("one", &feed(json!([news, news, sports])), live.clone())
        .await?;
    assert_eq!(group().await?, json!([["A", "News", "one"]]));
    source.sync("two", &feed(json!([news, sports])), live.clone()).await?;
    assert_eq!(group().await?, json!([["A", "News", "two"]]));
    source.sync("three", &feed(json!([sports])), live).await?;
    assert_eq!(group().await?, json!([["A", "Sports", "three"]]));
    Ok(())
}

/// A category that comes back brings its removed group back, flagged as new.
#[laravel::test]
async fn a_removed_group_returns_with_its_category(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let feed = json!({
        "get_live_categories": categories(&[("1", "News")]),
        "get_live_streams": [stream(1, "A", "1")],
    });
    let live = json!({"import_options": ["live"]});
    source.sync("one", &feed, live.clone()).await?;
    let id = source.rows("groups").await?[0]["id"].clone();
    source
        .set("groups", "News", Values::new().set("deleted_at", laravel::now()))
        .await?;
    source.sync("two", &feed, live).await?;
    assert_eq!(
        source.table("groups", ["id", "deleted_at", "new"]).await?,
        json!([[id, null, true]])
    );
    Ok(())
}

/// Group Auto Sort: live categories by the provider's order, then the VOD ones.
#[laravel::test]
async fn groups_and_categories_sort_by_the_providers_positions(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let feed = |live: &[(&str, &str)], series: &[(&str, &str)]| {
        json!({
            "get_live_categories": categories(live),
            // Not the categories' order, which is what counts
            "get_live_streams": [stream(1, "A", "2"), stream(2, "B", "1")],
            "get_vod_categories": categories(&[("10", "Movies")]),
            "get_vod_streams": [stream(3, "C", "10")],
            "get_series_categories": categories(series),
        })
    };
    let first = feed(&[("1", "News"), ("2", "Sports")], &[("20", "Drama"), ("21", "Comedy")]);
    let swapped = feed(&[("2", "Sports"), ("1", "News")], &[("21", "Comedy"), ("20", "Drama")]);
    let sorted = json!({"auto_sort_groups": true, "auto_sort_categories": true});
    let groups = async || source.table("groups", ["name", "sort_order"]).await;
    let series = async || source.table("categories", ["name", "sort_order"]).await;

    source.sync("one", &first, json!({})).await?;
    assert_eq!(
        groups().await?,
        json!([["Sports", 9999.0], ["News", 9999.0], ["Movies", 9999.0]])
    );
    source.sync("two", &first, sorted.clone()).await?;
    assert_eq!(
        groups().await?,
        json!([["Sports", 2.0], ["News", 1.0], ["Movies", 3.0]])
    );
    assert_eq!(series().await?, json!([["Drama", 1.0], ["Comedy", 2.0]]));
    source.sync("three", &swapped, sorted).await?;
    assert_eq!(
        groups().await?,
        json!([["Sports", 1.0], ["News", 2.0], ["Movies", 3.0]])
    );
    assert_eq!(series().await?, json!([["Drama", 2.0], ["Comedy", 1.0]]));
    // Off, the order is the user's again
    source.sync("four", &first, json!({})).await?;
    assert_eq!(
        groups().await?,
        json!([["Sports", 1.0], ["News", 2.0], ["Movies", 3.0]])
    );
    assert_eq!(series().await?, json!([["Drama", 2.0], ["Comedy", 1.0]]));
    Ok(())
}

// Providers that fail

/// Any list the provider doesn't answer fails the import before a channel is touched.
#[laravel::test]
async fn a_failed_list_fails_the_import_and_touches_no_channel(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let feed = json!({
        "get_live_categories": categories(&[("1", "News")]),
        "get_live_streams": [stream(1, "A", "1")],
        "get_vod_categories": categories(&[("10", "Movies")]),
        "get_vod_streams": [stream(2, "B", "10")],
        "get_series_categories": categories(&[("20", "Drama")]),
        "get_series": [show(3, "C", "20")],
    });
    source.sync("one", &feed, json!({})).await?;
    let tables = ["channels", "groups", "series", "categories", "source_groups"];
    let mut before = Vec::new();
    for table in tables {
        before.push(source.rows(table).await?);
    }

    for (action, content) in [
        ("get_live_categories", "Live categories"),
        ("get_live_streams", "Live streams"),
        ("get_vod_categories", "VOD categories"),
        ("get_vod_streams", "VOD streams"),
        ("get_series_categories", "Series categories"),
    ] {
        // Accepted, but not an answer
        let failing = with(feed.clone(), json!({"raw": {action: [202, "try later"]}}));
        let (outcome, deferred) = source.stage("two", &failing, json!({})).await;
        let Err(Failure::SendError { message, error }) = outcome else {
            panic!("{action}: {outcome:?}");
        };
        assert_eq!(message, format!("Error processing {content}: try later"));
        assert_eq!(error, "try later");
        // The account's status still reaches the playlist
        assert!(deferred.user_info.is_some(), "{action}");

        let failing = with(feed.clone(), json!({"raw": {action: [404, "nope"]}}));
        let (outcome, _) = source.stage("two", &failing, json!({})).await;
        let Err(Failure::Exception { message }) = outcome else {
            panic!("{action}: {outcome:?}");
        };
        assert_eq!(message, "HTTP request returned status code 404:\nnope\n", "{action}");
    }
    let refused = with(feed.clone(), json!({"raw": {"user": [403, ""]}}));
    let (outcome, deferred) = source.stage("two", &refused, json!({})).await;
    assert!(matches!(outcome, Err(Failure::Exception { .. })));
    assert!(deferred.user_info.is_none());

    for (table, before) in tables.iter().zip(before) {
        assert_eq!(source.rows(table).await?, before, "{table}");
    }
    Ok(())
}

#[laravel::test]
async fn a_malformed_stream_list_fails_the_import(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let feed = json!({"get_live_categories": categories(&[("1", "News")])});
    let live = json!({"import_options": ["live"]});
    for streams in [
        "<html>Offline</html>",
        r#"[{"name": "A", "stream_id": 1, "category_id": "1"}, {"na"#,
    ] {
        let feed = with(feed.clone(), json!({"raw": {"get_live_streams": [200, streams]}}));
        let (outcome, _) = source.stage("one", &feed, live.clone()).await;
        assert!(
            matches!(outcome, Err(Failure::Exception { .. })),
            "{streams}: {outcome:?}"
        );
    }
    // An item without a stream ID names what's missing
    let feed = with(feed, json!({"get_live_streams": [{"name": "A", "category_id": "1"}]}));
    let (outcome, _) = source.stage("one", &feed, live).await;
    let Err(Failure::Exception { message }) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(message, "Undefined property: stdClass::$stream_id");
    assert!(source.rows("channels").await?.is_empty());
    assert!(source.rows("groups").await?.is_empty());
    Ok(())
}

// Series listings

/// A listing that fails part way fails the import, so the completion never takes the series it
/// didn't list for removed ones.
#[laravel::test]
async fn a_failed_series_listing_fails_the_import(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let drama = json!([{"category_id": "20", "category_name": "Drama", "auto_enable": false}]);
    for (status, body, message) in [
        (202, "[]", "get_series returned HTTP 202 for category 20"),
        (200, "\u{89}PNG", "get_series returned a non-JSON body for category 20"),
        (200, "", "get_series returned a non-JSON body for category 20"),
        (404, "nope", "HTTP request returned status code 404"),
        (200, "[{\"series_id\": 1,", "Syntax error"),
    ] {
        let feed = json!({"raw": {"get_series": [status, body]}});
        let Err(series::Failed(failed)) = source.series("one", &feed, drama.clone()).await else {
            panic!("{status} {body} didn't fail");
        };
        assert!(failed.starts_with(message), "{failed}");
    }
    assert!(source.rows("series").await?.is_empty());
    Ok(())
}

#[laravel::test]
async fn a_second_series_listing_refreshes_only_what_the_provider_changed(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let drama = json!([{"category_id": "20", "category_name": "Drama", "auto_enable": true}]);
    let listed = |cover: &str, modified: i64, extra: Value| {
        let road = json!({
            "series_id": 1, "name": "Road", "category_id": "20", "plot": "Listed plot",
            "cover": cover, "last_modified": modified,
        });
        let river = json!({"series_id": 2, "name": "River", "category_id": "20", "cover": cover});
        json!({"get_series": [road, river, extra]})
    };
    let first = listed("http://img.example.test/1.jpg", 1_700_000_000, json!({}));
    source.series("one", &first, drama.clone()).await.unwrap_imported(2, 0);
    let ids = source.table("series", ["id"]).await?;
    source
        .set(
            "series",
            "Road",
            Values::new().set("enabled", false).set("plot", "My plot"),
        )
        .await?;
    // A cover from elsewhere may be the user's own match
    source
        .set(
            "series",
            "River",
            Values::new().set("cover", "https://image.tmdb.org/t/p/w500/r.jpg"),
        )
        .await?;

    let second = listed("http://img.example.test/2.jpg", 1_700_086_400, show(3, "Added", "20"));
    source.series("two", &second, drama.clone()).await.unwrap_imported(1, 1);
    let rows = source.rows("series").await?;
    assert_eq!(json!([[rows[0]["id"]], [rows[1]["id"]]]), ids);
    assert_eq!(
        source
            .table(
                "series",
                ["name", "enabled", "plot", "cover", "last_modified", "import_batch_no"]
            )
            .await?,
        json!([
            [
                "Road",
                false,
                "My plot",
                "http://img.example.test/2.jpg",
                "2023-11-15T22:13:20",
                "two"
            ],
            [
                "River",
                true,
                null,
                "https://image.tmdb.org/t/p/w500/r.jpg",
                null,
                "two"
            ],
            ["Added", true, null, null, null, "two"],
        ])
    );

    // The same listing again writes nothing but its batch
    source.series("three", &second, drama).await.unwrap_imported(0, 0);
    Ok(())
}

trait Counts {
    fn unwrap_imported(self, inserted: usize, updated: usize);
}

impl Counts for Result<series::Finished, series::Failed> {
    #[track_caller]
    fn unwrap_imported(self, inserted: usize, updated: usize) {
        match self {
            Ok(series::Finished::Imported {
                inserted: new,
                updated: changed,
            }) => assert_eq!((new, changed), (inserted, updated)),
            Ok(series::Finished::Reset) => panic!("the series import was reset"),
            Err(series::Failed(message)) => panic!("{message}"),
        }
    }
}

/// Series are inserted 100 at a time.
#[laravel::test]
async fn a_large_series_category_is_imported_whole(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let shows: Vec<Value> = (1..=250).map(|id| show(id, &format!("Show {id}"), "20")).collect();
    let drama = json!([{"category_id": "20", "category_name": "Drama", "auto_enable": true}]);
    let feed = json!({"get_series": shows});
    source.series("one", &feed, drama).await.unwrap_imported(250, 0);
    let listed = source.table("series", ["source_series_id"]).await?;
    assert_eq!(listed, (1..=250).map(|id| json!([id])).collect::<Value>());
    assert_eq!(source.table("categories", ["name"]).await?, json!([["Drama"]]));
    Ok(())
}

/// "Reset status" stops the channel and series writes still to come.
#[laravel::test]
async fn a_reset_stops_the_stages_after_it(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    let feed = json!({
        "get_live_categories": categories(&[("1", "News")]),
        "get_live_streams": [stream(1, "A", "1")],
        "get_series": [show(1, "B", "20")],
    });
    let queued_at = sync_reset::now();
    let (outcome, _) = source.stage("one", &feed, json!({"import_options": ["live"]})).await;
    let Ok(Outcome::Staged { stage_file, .. }) = outcome else {
        panic!("not staged: {outcome:?}");
    };
    laravel::task::sleep(std::time::Duration::from_millis(5)).await;
    sync_reset::record_reset("Playlist", source.playlist_id).await?;

    let chunks: chunks::Options = serde_json::from_value(json!({
        "playlist_id": source.playlist_id,
        "user_id": source.user_id,
        "batch_no": "one",
        "stage_file": stage_file,
        "live_chunks": 1,
        "vod_chunks": 0,
        "queued_at": queued_at,
    }))?;
    assert!(matches!(chunks::import(&chunks).await?, Finished::Reset));
    let drama = json!([{"category_id": "20", "category_name": "Drama", "auto_enable": true}]);
    let series = source.series_queued("one", &feed, drama, Some(queued_at)).await;
    assert!(matches!(series, Ok(series::Finished::Reset)));
    assert!(source.rows("channels").await?.is_empty());
    assert!(source.rows("series").await?.is_empty());
    Ok(())
}

// The completion

/// A provider with two of everything; `changed` drops one of each and adds another.
fn library(changed: bool) -> Value {
    let pick = |id: i64| if changed { id + 2 } else { id + 1 };
    json!({
        "get_live_categories": categories(&[("1", "News"), if changed { ("3", "Kids") } else { ("2", "Sports") }]),
        "get_live_streams": [
            stream(1, "Live 1", "1"),
            stream(pick(1), &format!("Live {}", pick(1)), if changed { "3" } else { "2" }),
        ],
        "get_vod_categories": categories(&[("10", "Movies")]),
        "get_vod_streams": [stream(1, "Film 1", "10"), stream(pick(1), &format!("Film {}", pick(1)), "10")],
        "get_series_categories": categories(&[("20", "Drama"), if changed { ("22", "Crime") } else { ("21", "Comedy") }]),
        "get_series": [
            show(1, "Show 1", "20"),
            show(pick(1), &format!("Show {}", pick(1)), if changed { "22" } else { "21" }),
        ],
    })
}

/// The names of a table's rows that aren't soft-deleted, sorted.
async fn names(source: &Source, table: &str) -> laravel::Result<Vec<String>> {
    let mut names: Vec<String> = source
        .rows(table)
        .await?
        .iter()
        .filter(|row| row.get("deleted_at").is_none_or(Value::is_null))
        .map(|row| row["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    Ok(names)
}

#[laravel::test]
async fn a_completed_sync_removes_and_logs_what_the_provider_dropped(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    source.sync("one", &library(false), json!({})).await?;
    let first = source.complete("one", json!({"is_new": true})).await?;
    assert!(matches!(first, Completion::Completed { .. }));
    // A first import has nothing to compare with
    assert!(source.rows("playlist_sync_statuses").await?.is_empty());
    assert_eq!(source.rows("channels").await?.len(), 4);
    source.yesterday().await?;

    let custom = Values::new()
        .set("user_id", source.user_id)
        .set("playlist_id", source.playlist_id);
    db::table("channels")
        .insert(
            custom
                .clone()
                .set("name", "Mine")
                .set("title", "Mine")
                .set("is_custom", true),
        )
        .await?;
    db::table("groups")
        .insert(
            custom
                .clone()
                .set("name", "My Group")
                .set("type", "live")
                .set("custom", true),
        )
        .await?;
    // Trashed over 30 days ago, and lately
    for (name, days) in [("Old", 31), ("Recent", 29)] {
        let then = laravel::now().timestamp().as_second() - days * 86400;
        db::table("groups")
            .insert(
                custom
                    .clone()
                    .set("name", name)
                    .set("type", "live")
                    .set("deleted_at", laravel::time::Timestamp::from_second(then)?),
            )
            .await?;
    }
    let comedy = source.rows("categories").await?[1]["id"].clone();

    let synced = source.sync("two", &library(true), json!({})).await?;
    assert_eq!(synced.previous_series_batch_no.as_deref(), Some("one"));
    let Completion::Completed {
        removed_category_ids, ..
    } = source.complete("two", json!({})).await?
    else {
        panic!("the sync was invalidated");
    };
    assert_eq!(json!(removed_category_ids), json!([comedy]));

    assert_eq!(
        names(&source, "channels").await?,
        ["Film 1", "Film 3", "Live 1", "Live 3", "Mine"]
    );
    assert_eq!(names(&source, "groups").await?, ["Kids", "Movies", "My Group", "News"]);
    assert_eq!(names(&source, "series").await?, ["Show 1", "Show 3"]);
    assert_eq!(names(&source, "categories").await?, ["Crime", "Drama"]);
    // The dropped group is only trashed
    let mut trashed: Vec<Value> = source.rows("groups").await?;
    trashed.retain(|group| !group["deleted_at"].is_null());
    let trashed: Vec<&Value> = trashed.iter().map(|group| &group["name"]).collect();
    assert_eq!(json!(trashed), json!(["Sports", "Recent"]));

    let statuses = source.rows("playlist_sync_statuses").await?;
    assert_eq!(statuses.len(), 1);
    let stats = &statuses[0]["sync_stats"];
    assert_eq!(stats["status"], "success");
    for (key, count) in [
        ("removed_groups", 1),
        ("added_groups", 1),
        ("removed_channels", 2),
        ("added_channels", 2),
        ("removed_series", 1),
        ("added_series", 1),
        ("removed_categories", 1),
        ("added_categories", 1),
    ] {
        assert_eq!(stats[key], count, "{key}");
    }
    let entry = |kind: &str, content: &str, status: &str, name: &str| [kind, content, status, name].map(str::to_owned);
    assert_eq!(
        source.log().await?,
        [
            entry("category", "series", "added", "Crime"),
            entry("category", "series", "removed", "Comedy"),
            entry("channel", "live", "added", "Live 3"),
            entry("channel", "live", "removed", "Live 2"),
            entry("channel", "vod", "added", "Film 3"),
            entry("channel", "vod", "removed", "Film 2"),
            entry("group", "live", "added", "Kids"),
            entry("group", "live", "removed", "Sports"),
            entry("series", "series", "added", "Show 3"),
            entry("series", "series", "removed", "Show 2"),
        ]
    );
    Ok(())
}

#[laravel::test]
async fn sync_logs_can_be_off(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    source.sync("one", &library(false), json!({})).await?;
    source.sync("two", &library(true), json!({})).await?;
    source.complete("two", json!({"sync_logs_disabled": true})).await?;
    assert!(source.rows("playlist_sync_statuses").await?.is_empty());
    assert_eq!(
        names(&source, "channels").await?,
        ["Film 1", "Film 3", "Live 1", "Live 3"]
    );
    Ok(())
}

/// A list that comes back empty is a provider's blip: that content stays, whatever the
/// invalidation settings, and the rest is still cleaned up.
#[laravel::test]
async fn an_empty_list_removes_nothing_of_its_kind(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    source.sync("one", &library(false), json!({})).await?;
    let no_vod = with(
        library(true),
        json!({"get_vod_streams": [], "get_series_categories": []}),
    );
    source.sync("two", &no_vod, json!({})).await?;
    source.complete("two", json!({"running_series_import": false})).await?;
    assert_eq!(
        names(&source, "channels").await?,
        ["Film 1", "Film 2", "Live 1", "Live 3"]
    );
    assert_eq!(names(&source, "groups").await?, ["Kids", "Movies", "News"]);
    // Series only go when their import ran
    assert_eq!(names(&source, "series").await?, ["Show 1", "Show 2"]);
    assert_eq!(names(&source, "categories").await?, ["Comedy", "Drama"]);

    let no_live = with(library(false), json!({"get_live_streams": []}));
    source.sync("three", &no_live, json!({})).await?;
    source.complete("three", json!({})).await?;
    assert_eq!(
        names(&source, "channels").await?,
        ["Film 1", "Film 2", "Live 1", "Live 3"]
    );
    assert_eq!(names(&source, "groups").await?, ["Kids", "Movies", "News"]);
    Ok(())
}

/// Content the user stopped importing goes with the next sync.
#[laravel::test]
async fn vod_goes_once_its_import_is_off(_app: Application) -> laravel::Result<()> {
    let source = source(Values::new()).await?;
    source.sync("one", &library(false), json!({})).await?;
    source
        .sync("two", &library(false), json!({"import_options": ["live"]}))
        .await?;
    source
        .complete(
            "two",
            json!({"running_vod_import": false, "running_series_import": false}),
        )
        .await?;
    assert_eq!(names(&source, "channels").await?, ["Live 1", "Live 2"]);
    assert_eq!(names(&source, "groups").await?, ["News", "Sports"]);
    Ok(())
}

/// Past a threshold the sync is called off: what it added goes, and nothing is removed.
#[laravel::test]
async fn an_invalidated_sync_keeps_what_it_would_have_removed(_app: Application) -> laravel::Result<()> {
    let limits = |channels: i64, groups: i64, series: i64| {
        json!({"invalidate": {
            "enabled": true, "threshold": channels, "group_threshold": groups, "series_threshold": series,
        }})
    };
    let source = source(Values::new()).await?;
    source.sync("one", &library(false), json!({})).await?;
    source.yesterday().await?;
    // Two channels go and none come
    let mut fewer = library(true);
    fewer["get_live_streams"].as_array_mut().unwrap().pop();
    fewer["get_vod_streams"].as_array_mut().unwrap().pop();

    let before = (names(&source, "channels").await?, names(&source, "groups").await?);
    for (batch, limits, reason) in [
        (
            "two",
            limits(1, 10, 10),
            "The channel count would have been 2 after import, which is less than the current count of 4 minus the threshold of 1.",
        ),
        (
            "three",
            limits(10, 0, 10),
            "1 groups/categories would have been removed, which exceeds the threshold of 0.",
        ),
    ] {
        source.sync(batch, &fewer, json!({})).await?;
        let Completion::Canceled {
            reason: given, message, ..
        } = source.complete(batch, limits).await?
        else {
            panic!("{batch} wasn't invalidated");
        };
        assert_eq!(given, reason);
        assert_eq!(message, format!("Playlist Sync Invalidated: {reason}"));
        assert_eq!(
            (names(&source, "channels").await?, names(&source, "groups").await?),
            before
        );
        assert_eq!(names(&source, "series").await?.len(), 3);
        let status = source.rows("playlist_sync_statuses").await?.pop().unwrap();
        assert_eq!(status["sync_stats"]["status"], "canceled");
        assert_eq!(status["sync_stats"]["message"], message);
    }

    // The channels and the group it added are taken back
    let synced = source.sync("four", &library(true), json!({})).await?;
    assert_eq!(names(&source, "channels").await?.len(), 6);
    let series = with(
        limits(10, 10, 0),
        json!({"previous_series_batch_no": synced.previous_series_batch_no}),
    );
    let Completion::Canceled { reason, .. } = source.complete("four", series).await? else {
        panic!("the series weren't counted");
    };
    assert_eq!(
        reason,
        "1 series would have been removed, which exceeds the threshold of 0."
    );
    assert_eq!(
        (names(&source, "channels").await?, names(&source, "groups").await?),
        before
    );

    // Within the limits it goes ahead
    source.sync("five", &library(true), json!({})).await?;
    let completed = source.complete("five", limits(10, 10, 10)).await?;
    assert!(matches!(completed, Completion::Completed { .. }));
    assert_eq!(
        names(&source, "channels").await?,
        ["Film 1", "Film 3", "Live 1", "Live 3"]
    );
    Ok(())
}
