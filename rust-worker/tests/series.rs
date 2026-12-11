//! Series: the playlist tabs, the filters, search and counts, the sort cell and switch, and
//! the header's merge, metadata, TMDB, .strm sync, date sort and Find & Replace actions.

use app::jobs::{FindAndReplace, MergePlaylistSeries, ProcessSeriesMetadata, RunFollowUps, Unmerge};
use app::models::User;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::json;

async fn user(email: &str) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn playlist(user: &User, name: &str) -> laravel::Result<i64> {
    insert(
        "playlists",
        Values::new()
            .set("name", name)
            .set("uuid", laravel::str::uuid())
            .set("user_id", user.id),
    )
    .await
}

async fn series(user: &User, playlist: i64, name: &str, values: Values) -> laravel::Result<i64> {
    insert(
        "series",
        values
            .set("name", name)
            .set("import_batch_no", "batch")
            .set("user_id", user.id)
            .set("playlist_id", playlist),
    )
    .await
}

/// A season with an episode of `series`.
async fn episode(user: &User, playlist: i64, series: i64, values: Values) -> laravel::Result<i64> {
    let season = insert(
        "seasons",
        Values::new()
            .set("name", "Season 1")
            .set("import_batch_no", "batch")
            .set("user_id", user.id)
            .set("playlist_id", playlist)
            .set("series_id", series),
    )
    .await?;
    insert(
        "episodes",
        values
            .set("title", "Pilot")
            .set("import_batch_no", "batch")
            .set("user_id", user.id)
            .set("playlist_id", playlist)
            .set("series_id", series)
            .set("season_id", season),
    )
    .await
}

#[laravel::test]
async fn lists_the_series_with_their_filters(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let first = playlist(&alice, "A Provider").await?;
    let second = playlist(&alice, "B Provider").await?;
    let drama = series(
        &alice,
        first,
        "Drama",
        Values::new()
            .set("sort", 1)
            .set("enabled", true)
            .set("plot", "A long story.")
            .set("tmdb_id", "42")
            .set("metadata", json!({"tvdb_id": "7"})),
    )
    .await?;
    let comedy = series(&alice, first, "Comedy", Values::new().set("sort", 2)).await?;
    db::table("series")
        .filter(col("id").eq(comedy))
        .update(Values::new().set("import_batch_no", "dvr"))
        .await?;
    let other = series(&alice, second, "Other", Values::new().set("sort", 3)).await?;
    episode(
        &alice,
        first,
        drama,
        Values::new()
            .set("probe_enabled", true)
            .set("stream_stats_probed_at", laravel::now())
            .set("stream_stats", json!([{"codec": "h264"}])),
    )
    .await?;
    episode(
        &alice,
        first,
        comedy,
        Values::new()
            .set("probe_enabled", false)
            .set("stream_stats_probed_at", laravel::now()),
    )
    .await?;
    let theirs = playlist(&bob, "Bob's").await?;
    series(&bob, theirs, "Theirs", Values::new()).await?;

    app.get("/series")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("series/Index")
        .equals("table.tabs.0.badge", 3)
        .equals("table.tabs.1.label", "A Provider")
        .equals("table.tabs.1.badge", 2)
        .equals("table.pagination.total", 3)
        .equals("table.rows.0.key", drama.to_string())
        .equals("table.rows.0.descriptions.name", "A long story.")
        .equals("table.rows.0.cells.has_metadata", "yes")
        .equals("table.rows.0.tooltips.has_metadata", "TMDB: 42 | TVDB: 7")
        .equals("table.rows.0.cells.seasons_count", 1)
        .equals("table.rows.0.cells.episodes_count", 1)
        .equals("table.rows.0.cells.probed_episodes_count", 1)
        .equals("table.rows.1.cells.dvr_source", "DVR")
        .equals("table.rows.1.cells.probe_failed_episodes_count", 1)
        .equals("table.rows.1.tooltips.has_metadata", "No TMDB/TVDB/IMDB IDs available");

    for (filter, expected) in [
        ("ids=has_metadata".to_owned(), drama),
        (format!("ids=missing_metadata&activeTab=playlist_{first}"), comedy),
        ("status=enabled".to_owned(), drama),
        ("probe=probe_enabled".to_owned(), drama),
        ("probe=probe_failed".to_owned(), comedy),
        ("probe=not_probed".to_owned(), other),
        (format!("activeTab=playlist_{second}"), other),
        ("search=drama".to_owned(), drama),
    ] {
        app.get(format!("/series?{filter}"))
            .acting_as(&alice)
            .await
            .assert_inertia()
            .equals("table.pagination.total", 1)
            .equals("table.rows.0.key", expected.to_string());
    }
    app.get("/series?sort=episodes_count&direction=desc&activeTab=playlist_".to_owned() + &first.to_string())
        .acting_as(&alice)
        .await
        .assert_ok();

    app.put(format!("/series/{comedy}/cells"))
        .acting_as(&alice)
        .json(json!({"sort": "7"}))
        .await
        .assert_redirect();
    app.get("/series?search=comedy")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.rows.0.cells.sort", "7");
    app.put(format!("/series/{comedy}/cells"))
        .acting_as(&alice)
        .json(json!({"sort": "-1"}))
        .await
        .assert_unprocessable();
    app.put(format!("/series/{comedy}/flags"))
        .acting_as(&alice)
        .json(json!({"enabled": true}))
        .await
        .assert_redirect();
    let enabled: bool = db::table("series")
        .filter(col("id").eq(comedy))
        .value("enabled")
        .await?
        .or_abort(404)?;
    assert!(enabled);
    app.put(format!("/series/{comedy}/flags"))
        .acting_as(&bob)
        .json(json!({"enabled": false}))
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn running_the_header_actions(app: Application) -> laravel::Result<()> {
    let queue = queue::fake()
        .only::<ProcessSeriesMetadata>()
        .only::<RunFollowUps>()
        .only::<MergePlaylistSeries>()
        .only::<Unmerge>()
        .only::<FindAndReplace>();
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider").await?;
    let failover = playlist(&alice, "Failover").await?;
    let older = series(
        &alice,
        provider,
        "Older",
        Values::new().set("release_date", "1990-01-01").set("sort", 1),
    )
    .await?;
    let newer = series(
        &alice,
        provider,
        "Newer",
        Values::new().set("release_date", "2020-01-01").set("sort", 2),
    )
    .await?;

    app.post("/series/process-metadata")
        .acting_as(&alice)
        .json(json!({"all_playlists": true}))
        .await
        .assert_redirect();
    queue.assert_pushed::<ProcessSeriesMetadata>();
    // A playlist is required when "All Playlists" is off
    app.post("/series/sync-strm")
        .acting_as(&alice)
        .json(json!({"all_playlists": false}))
        .await
        .assert_unprocessable();
    app.post("/series/sync-strm")
        .acting_as(&alice)
        .json(json!({"all_playlists": false, "playlist": provider.to_string()}))
        .await
        .assert_redirect();
    queue.assert_pushed::<RunFollowUps>();

    app.post("/series/merge")
        .acting_as(&alice)
        .json(json!({
            "playlist_id": provider.to_string(),
            "failover_playlists": [{"playlist_failover_id": failover.to_string()}],
        }))
        .await
        .assert_redirect();
    queue.assert_pushed::<MergePlaylistSeries>();
    app.post("/series/unmerge")
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_redirect();
    queue.assert_pushed::<Unmerge>();

    app.post("/series/find-replace")
        .acting_as(&alice)
        .json(json!({"all_series": false, "series": [older.to_string()], "use_regex": false, "column": "name", "find_replace": "Old", "replace_with": "New"}))
        .await
        .assert_redirect();
    queue.assert_pushed::<FindAndReplace>();
    app.get("/series/search?search=new")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("0.value", newer.to_string());

    app.post("/series/sort-date")
        .acting_as(&alice)
        .json(json!({"playlist": provider.to_string(), "column": "release_date", "sort": "DESC"}))
        .await
        .assert_redirect();
    let first: i64 = db::table("series")
        .filter(col("playlist_id").eq(provider))
        .order_by(col("sort").asc())
        .value("id")
        .await?
        .or_abort(404)?;
    assert_eq!(first, newer);

    // Another user's playlist isn't found
    let bob = user("bob@example.com").await?;
    app.post("/series/sort-date")
        .acting_as(&bob)
        .json(json!({"playlist": provider.to_string(), "column": "release_date", "sort": "DESC"}))
        .await
        .assert_not_found();
    Ok(())
}
