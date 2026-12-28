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
    // `.test` hosts may resolve to private addresses
    app::support::settings::GeneralSettings::save(vec![("allow_private_addresses".into(), json!(true))]).await?;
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

/// Watch looks up a title's (or an aired episode's) releases, each opening in the in-app
/// player through a signed live token, so the resolved URL never reaches the browser, with
/// the watch details its progress is saved with.
#[laravel::test]
async fn watching_a_title_picks_a_release_for_the_player(app: Application) -> laravel::Result<()> {
    // `.test` hosts may resolve to private addresses
    app::support::settings::GeneralSettings::save(vec![("allow_private_addresses".into(), json!(true))]).await?;
    let _http = client::fake()
        .with(
            "https://aiostreams.test/abc/meta/movie/tt1.json*",
            json!({"meta": {"id": "tt1", "name": "Heat", "releaseInfo": "1995", "poster": "https://img.test/heat.jpg"}}),
        )
        .with(
            "https://aiostreams.test/abc/meta/series/tt2.json*",
            json!({"meta": {
                "id": "tt2",
                "name": "Show",
                "videos": [
                    {"season": 1, "episode": 1, "title": "Pilot", "released": "2020-01-01", "thumbnail": "https://img.test/pilot.jpg"},
                    {"season": 1, "episode": 2, "title": "Later", "released": "2099-01-01"},
                ],
            }}),
        )
        .with(
            "https://aiostreams.test/abc/stream/movie/tt1.json",
            json!({"streams": [
                {"name": "Debrid 4K", "title": "Heat.1995.2160p.mkv", "url": "https://debrid.test/heat.mkv?token=secret"},
                {"name": "Torrent only", "infoHash": "abc123"},
            ]}),
        )
        .with(
            "https://aiostreams.test/abc/stream/series/tt2:1:1.json",
            json!({"streams": [{"title": "Show.S01E01.mp4", "url": "https://debrid.test/pilot.mp4"}]}),
        )
        .with("*", client::response().status(404))
        .prevent_stray_requests();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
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
            .set("aiostreams_tmdb_enrich", false),
    )
    .await?;
    php_cache::forget_many(&[
        format!("aiostreams:videos:{aio}:tt2"),
        format!("aiostreams:browse-meta:{aio}:movie:tt1"),
        format!("aiostreams:browse-meta:{aio}:series:tt2"),
        format!("aiostreams:browse-meta:{aio}:movie:tt9"),
    ])
    .await;
    let base = format!("/media-server-integrations/{aio}/browse");

    // A movie: the release with a URL, proxied, and the one without left out
    let response = app
        .get(format!("{base}/streams?type=movie&id=tt1"))
        .acting_as(&alice)
        .await;
    response
        .assert_ok()
        .assert_json_count_at("streams", 1)
        .assert_json_path("streams.0.name", "Debrid 4K")
        .assert_json_path("streams.0.details", "Heat.1995.2160p.mkv")
        .assert_json_path("streams.0.item.content_type", "aiostreams")
        .assert_json_path("streams.0.item.format", "mkv")
        .assert_json_path("streams.0.item.display_title", "Heat")
        .assert_json_path("streams.0.item.aiostreams.aio_item_id", "tt1")
        .assert_json_path("streams.0.item.aiostreams.aio_integration_id", aio)
        .assert_json_path("streams.0.item.aiostreams.year", "1995")
        .assert_json_path("streams.0.item.aiostreams.thumbnail_url", "https://img.test/heat.jpg")
        .assert_json_path("message", serde_json::Value::Null);
    let url = response.json()["streams"][0]["item"]["url"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(url.starts_with(&format!("/aiostreams-media/{aio}/live/")), "{url}");
    assert!(!url.contains("debrid.test"), "{url}");
    let token = url.split('/').nth(4).unwrap_or_default();
    let resolved = php_cache::get(&app::proxy::upstream::aiostreams_live_cache_key(aio, token)).await;
    assert_eq!(resolved, Some(json!("https://debrid.test/heat.mkv?token=secret")));

    // An aired episode: its own lookup and watch details
    app.get(format!("{base}/streams?type=series&id=tt2&season=1&episode=1"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_count_at("streams", 1)
        .assert_json_path("streams.0.name", "Show.S01E01.mp4")
        .assert_json_path("streams.0.details", serde_json::Value::Null)
        .assert_json_path("streams.0.item.format", "mp4")
        .assert_json_path("streams.0.item.display_title", "Show - S01E01 - Pilot")
        .assert_json_path("streams.0.item.season_number", 1)
        .assert_json_path("streams.0.item.aiostreams.episode_title", "Pilot")
        .assert_json_path("streams.0.item.aiostreams.episode_number", 1)
        .assert_json_path("streams.0.item.aiostreams.thumbnail_url", "https://img.test/pilot.jpg");

    // Nothing to pick: an unaired episode (not looked up), a series without an episode, a
    // failed lookup
    app.get(format!("{base}/streams?type=series&id=tt2&season=1&episode=2"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_count_at("streams", 0)
        .assert_json_path("message", "This episode has not aired yet");
    app.get(format!("{base}/streams?type=series&id=tt2"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("message", "No playable streams found");
    app.get(format!("{base}/streams?type=movie&id=tt9"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("message", "Failed to load streams");

    // Only the integration's owner
    app.get(format!("{base}/streams?type=movie&id=tt1"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    Ok(())
}

/// Continue Watching lists the titles started from the catalog and not finished, at least 30
/// seconds in, latest first, from the viewer the player saves their progress under.
#[laravel::test]
async fn continue_watching_lists_the_titles_started(app: Application) -> laravel::Result<()> {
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
            .set("manifest_url", "https://aiostreams.test/abc/manifest.json"),
    )
    .await?;
    let base = format!("/media-server-integrations/{aio}/browse");

    // Nothing watched yet: no viewer, no row
    app.get(&base)
        .acting_as(&alice)
        .await
        .assert_inertia()
        .has_count("continue_watching", 0);

    let viewer = insert(
        "playlist_viewers",
        Values::new()
            .set("ulid", "01JABCDEFGHJKMNPQRSTVWXYZ0")
            .set("name", "alice")
            .set("is_admin", true)
            .set("viewerable_type", "playlist")
            .set("viewerable_id", library),
    )
    .await?;
    let progress = |item: &str, position: i32, completed: bool, integration: i64, minutes_ago: i64| {
        db::table("viewer_watch_progress").insert_get_id(
            Values::new()
                .set("playlist_viewer_id", viewer)
                .set("content_type", "aiostreams")
                .set("aio_item_id", item)
                .set("aio_integration_id", integration)
                .set("title", item)
                .set("position_seconds", position)
                .set("duration_seconds", 6000)
                .set("completed", completed)
                .set(
                    "last_watched_at",
                    laravel::now() - laravel::time::Span::new().minutes(minutes_ago),
                ),
            "id",
        )
    };
    let movie = progress("tt1", 1500, false, aio, 10).await?;
    let episode = progress("tt2", 600, false, aio, 5).await?;
    db::table("viewer_watch_progress")
        .filter(col("id").eq(episode))
        .update(
            Values::new()
                .set("season_number", 2)
                .set("episode_number", 3)
                .set("episode_title", "Return")
                .set("backdrop_url", "https://img.test/show.jpg"),
        )
        .await?;
    // Left out: finished, barely started, another integration's
    progress("tt3", 3000, true, aio, 1).await?;
    progress("tt4", 20, false, aio, 1).await?;
    progress("tt5", 900, false, aio + 1000, 1).await?;

    app.get(&base)
        .acting_as(&alice)
        .await
        .assert_inertia()
        .has_count("continue_watching", 2)
        .equals("continue_watching.0.id", episode)
        .equals("continue_watching.0.type", "series")
        .equals("continue_watching.0.aio_item_id", "tt2")
        .equals("continue_watching.0.season", 2)
        .equals("continue_watching.0.episode", 3)
        .equals("continue_watching.0.episode_title", "Return")
        .equals("continue_watching.0.image", "https://img.test/show.jpg")
        .equals("continue_watching.0.percent", 10)
        .equals("continue_watching.0.duration", "1h 40m")
        .equals("continue_watching.1.id", movie)
        .equals("continue_watching.1.type", "movie")
        .equals("continue_watching.1.percent", 25);
    Ok(())
}
