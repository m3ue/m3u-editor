//! An AIOStreams server's Browse Catalog page: its catalogs, a row's page, the search, a
//! title's details and seasons, and "Add to Library" for a movie, picked episodes and a bulk
//! selection.

use app::jobs::{
    AddAioStreamsItemsToLibrary, NotifyAioStreamsResolutionComplete, ResolveAioStreamsChannel, ResolveAioStreamsEpisode,
};
use app::models::User;
use app::support::php_cache::{self, CacheLock};
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::json;

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn user(email: &str) -> laravel::Result<User> {
    let id = insert(
        "users",
        Values::new()
            .set("name", email)
            .set("email", email)
            .set("password", "unused")
            // Media Servers are for users who may use integrations
            .set("permissions", json!(["use_integrations"]))
            .set("created_at", laravel::now())
            .set("updated_at", laravel::now()),
    )
    .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

fn http() -> client::HttpFake {
    client::fake()
        .with(
            "https://aiostreams.test/abc/catalog/movie/top.json",
            json!({"metas": [
                {"id": "tt1", "type": "movie", "name": "Heat"},
                {"type": "movie", "name": "No id"},
            ]}),
        )
        .with(
            "https://aiostreams.test/abc/catalog/movie/top/search=heat.json",
            json!({"metas": [
                {"id": "tt1", "type": "movie", "name": "Heat"},
                {"id": "tt1", "type": "movie", "name": "Heat again"},
            ]}),
        )
        .with(
            "https://aiostreams.test/abc/meta/movie/tt1.json*",
            json!({"meta": {"id": "tt1", "name": "Heat", "releaseInfo": "1995"}}),
        )
        .with(
            "https://aiostreams.test/abc/meta/series/tt2.json*",
            json!({"meta": {
                "id": "tt2",
                "name": "Show",
                "videos": [
                    {"season": 1, "episode": 1, "title": "Pilot", "released": "2020-01-01"},
                    {"season": 2, "episode": 1, "name": "Return", "released": "2021-01-01"},
                    {"season": 2, "episode": 2, "title": "Later", "released": "2099-01-01"},
                ],
            }}),
        )
        .with("*", client::response().status(404))
}

#[laravel::test]
async fn browsing_an_aiostreams_catalog_and_adding_titles(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let _http = http();
    let alice = user("alice@example.com").await?;
    let library = insert(
        "playlists",
        Values::new()
            .set("name", "AIOStreams")
            .set("uuid", laravel::str::uuid())
            .set("user_id", alice.id),
    )
    .await?;
    let aio = insert(
        "media_server_integrations",
        Values::new()
            .set("name", "Addon")
            .set("type", "aiostreams")
            .set("user_id", alice.id)
            .set("playlist_id", library)
            .set("manifest_url", "https://aiostreams.test/abc/manifest.json")
            .set("aiostreams_tmdb_enrich", false)
            .set("aiostreams_enable_all_catalogs", false)
            .set("aiostreams_selected_catalog_ids", json!(["top_movie", "shows_series"]))
            .set(
                "aiostreams_catalogs",
                json!([
                    {"id": "top", "type": "movie", "name": "Top Movies", "searchable": true},
                    {"id": "shows", "type": "series", "name": "Shows"},
                    {"id": "hidden", "type": "movie", "name": "Not picked"},
                ]),
            ),
    )
    .await?;
    // The page caches outlive a test's database
    php_cache::forget_many(&[
        format!("aiostreams_row_{aio}_top_movie"),
        format!("aiostreams:videos:{aio}:tt2"),
        format!("aiostreams:browse-meta:{aio}:movie:tt1"),
        format!("aiostreams:browse-meta:{aio}:series:tt2"),
    ])
    .await;
    let base = format!("/media-server-integrations/{aio}/browse");

    app.get(&base)
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .has_count("catalogs", 2)
        .equals("catalogs.0.kind", "movie")
        .equals("catalogs.0.searchable", true)
        .equals("catalogs.1.name", "Shows")
        .equals("max_items", 100);

    app.get(format!("{base}/catalog?type=movie&id=top"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_count_at("items", 1)
        .assert_json_path("items.0.name", "Heat");
    // Only the integration's own catalogs are fetched
    app.get(format!("{base}/catalog?type=movie&id=hidden"))
        .acting_as(&alice)
        .await
        .assert_not_found();

    app.get(format!("{base}/search?term=heat&type=all"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_count(1)
        .assert_json_path("0.name", "Heat");

    app.get(format!("{base}/detail?type=series&id=tt2"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("meta.name", "Show")
        .assert_json_path("seasons", json!([1, 2]))
        .assert_json_path("season", 1)
        .assert_json_path("episodes.0.title", "Pilot")
        .assert_json_path("episodes.0.released", "Jan 1, 2020");
    app.get(format!("{base}/detail?type=series&id=tt2&season=2"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("episodes.0.title", "Return")
        .assert_json_path("episodes.0.aired", true)
        .assert_json_path("episodes.1.aired", false);

    app.post(format!("{base}/add"))
        .acting_as(&alice)
        .json(json!({"type": "movie", "id": "tt1"}))
        .await
        .assert_redirect();
    app.post(format!("{base}/add"))
        .acting_as(&alice)
        .json(json!({"type": "movie", "id": "tt1"}))
        .await
        .assert_redirect();
    let movies: Vec<i64> = db::table("channels")
        .filter(col("aio_item_id").eq("tt1"))
        .pluck("id")
        .await?;
    assert_eq!(movies.len(), 1);
    assert_eq!(
        queue.pushed::<NotifyAioStreamsResolutionComplete>()[0].channel_ids,
        movies
    );

    app.post(format!("{base}/episodes"))
        .acting_as(&alice)
        .json(json!({"id": "tt2", "episodes": ["2:1", "2:2"]}))
        .await
        .assert_redirect();
    let series: i64 = db::table("series")
        .filter(col("aio_item_id").eq("tt2"))
        .value("id")
        .await?
        .expect("the series");
    let episodes: Vec<(String, String)> = db::table("episodes")
        .select(["aio_item_id", "aio_resolution_status"])
        .filter(col("series_id").eq(series))
        .order_by("episode_num")
        .get()
        .await?;
    assert_eq!(
        episodes,
        vec![
            ("tt2:2:1".to_owned(), "pending".to_owned()),
            ("tt2:2:2".to_owned(), "scheduled".to_owned())
        ]
    );

    let too_many: Vec<_> = (0..11)
        .map(|index| json!({"type": "series", "id": format!("tt-{index}")}))
        .collect();
    app.post(format!("{base}/bulk"))
        .acting_as(&alice)
        .json(json!({"items": too_many, "include_latest_season": true}))
        .await
        .assert_invalid(&["include_latest_season"]);
    app.post(format!("{base}/bulk"))
        .acting_as(&alice)
        .json(json!({
            "items": [{"type": "movie", "id": "tt9"}, {"type": "movie", "id": "tt9"}, {"type": "tv", "id": "x"}],
            "profile_id": null,
        }))
        .await
        .assert_redirect();
    let bulk = queue.pushed::<AddAioStreamsItemsToLibrary>();
    assert_eq!(bulk.len(), 1);
    assert_eq!(bulk[0].items, vec![json!({"type": "movie", "id": "tt9"})]);

    let bob = user("bob@example.com").await?;
    app.get(&base).acting_as(&bob).await.assert_not_found();

    for id in movies {
        CacheLock::force_release(&format!(
            "laravel_unique_job:App\\Jobs\\ResolveAioStreamsChannel:resolve-aio-channel-{id}"
        ))
        .await;
    }
    let episode_ids: Vec<i64> = db::table("episodes")
        .filter(col("series_id").eq(series))
        .pluck("id")
        .await?;
    for id in episode_ids {
        CacheLock::force_release(&format!(
            "laravel_unique_job:App\\Jobs\\ResolveAioStreamsEpisode:resolve-aio-episode-{id}"
        ))
        .await;
    }
    assert_eq!(queue.pushed::<ResolveAioStreamsChannel>().len(), 1);
    // The unaired episode waits for its air date
    assert_eq!(queue.pushed::<ResolveAioStreamsEpisode>().len(), 1);
    Ok(())
}
