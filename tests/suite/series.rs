//! Series: the playlist tabs, the filters, search and counts, the sort cell and switch, and
//! the header's merge, metadata, TMDB, .strm sync, date sort and Find & Replace actions, the
//! bulk and row actions, and the edit page with its episodes.

use app::jobs::{
    CacheNow, FindAndReplace, MergePlaylistSeries, NotifyAioStreamsResolutionComplete, ProbeVodStreams,
    ProcessSeriesMetadata, QueueCachedContentDownloads, ResolveAioStreamsEpisode, RunFollowUps, SyncXtreamSeries,
    Unmerge,
};
use app::models::User;
use app::playlist::follow_ups::FollowUp;
use app::support::php_cache::CacheLock;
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
    // A playlist is required when "All Sources" is off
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
    queue.assert_pushed_where::<RunFollowUps>(|job| {
        matches!(&job.steps[..], [FollowUp::SeriesStrm(scope)] if scope.playlist_id == Some(provider) && scope.notify)
    });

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

async fn column<T: laravel::db::Decode + Send + 'static>(
    table: &str,
    id: i64,
    name: &str,
) -> laravel::Result<Option<T>> {
    Ok(db::table(table)
        .filter(col("id").eq(id))
        .value::<Option<T>>(name)
        .await?
        .flatten())
}

#[laravel::test]
async fn running_the_bulk_and_row_actions(app: Application) -> laravel::Result<()> {
    let queue = queue::fake()
        .only::<ProcessSeriesMetadata>()
        .only::<RunFollowUps>()
        .only::<FindAndReplace>()
        .only::<ProbeVodStreams>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let provider = playlist(&alice, "Provider").await?;
    let other_provider = playlist(&alice, "Other").await?;
    let drama = series(&alice, provider, "Drama", Values::new()).await?;
    let comedy = series(&alice, provider, "Comedy", Values::new()).await?;
    let elsewhere = series(&alice, other_provider, "Elsewhere", Values::new()).await?;
    let pilot = episode(&alice, provider, drama, Values::new().set("probe_enabled", false)).await?;
    let category = insert(
        "categories",
        Values::new()
            .set("name", "Dramas")
            .set("name_internal", "Dramas")
            .set("user_id", alice.id)
            .set("playlist_id", provider),
    )
    .await?;
    let keys = json!([drama.to_string(), comedy.to_string(), elsewhere.to_string()]);

    app.get("/series")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.bulk_actions.0.name", "playlist_groups")
        .equals("table.row_actions.0.name", "actions")
        // Edit opens in a sheet over the list
        .equals("table.row_actions.1.name", "edit")
        .equals("table.row_actions.1.slide_over", true);

    // A series of another playlist is skipped
    app.post("/series/move")
        .acting_as(&alice)
        .json(json!({"keys": keys, "category": [category.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(column::<i64>("series", drama, "category_id").await?, Some(category));
    assert_eq!(column::<i64>("series", elsewhere, "category_id").await?, None);
    app.get(format!("/series/{elsewhere}/move-targets"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json(json!([]));

    app.post("/series/poster")
        .acting_as(&alice)
        .json(json!({"keys": keys, "cover": "https://images.test/poster.jpg"}))
        .await
        .assert_redirect();
    assert_eq!(
        column::<String>("series", comedy, "cover").await?.as_deref(),
        Some("https://images.test/poster.jpg")
    );
    app.post("/series/poster")
        .acting_as(&alice)
        .json(json!({"keys": keys, "cover": "not a url"}))
        .await
        .assert_unprocessable();

    app.post("/series/disable")
        .acting_as(&alice)
        .json(json!({"keys": keys}))
        .await
        .assert_redirect();
    assert_eq!(column::<bool>("series", drama, "enabled").await?, Some(false));
    app.post("/series/enable-probing")
        .acting_as(&alice)
        .json(json!({"keys": [drama.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(column::<bool>("episodes", pilot, "probe_enabled").await?, Some(true));

    for path in ["process", "sync-strm-selected", "probe"] {
        app.post(format!("/series/{path}"))
            .acting_as(&alice)
            .json(json!({"keys": keys}))
            .await
            .assert_redirect();
    }
    queue.assert_pushed::<ProcessSeriesMetadata>();
    // The owner is notified once the files are written (#1947)
    queue.assert_pushed_where::<RunFollowUps>(|job| {
        matches!(&job.steps[..], [FollowUp::SeriesStrm(scope)] if scope.ids.as_ref().is_some_and(|ids| ids.contains(&drama)) && scope.notify)
    });
    queue.assert_pushed::<ProbeVodStreams>();
    app.post("/series/find-replace-selected")
        .acting_as(&alice)
        .json(json!({"keys": keys, "use_regex": false, "column": "genre", "find_replace": "Drama", "replace_with": "Crime"}))
        .await
        .assert_redirect();
    queue.assert_pushed::<FindAndReplace>();

    for path in ["process", "sync-strm", "probe"] {
        app.post(format!("/series/{drama}/{path}"))
            .acting_as(&alice)
            .json(json!({}))
            .await
            .assert_redirect();
        app.post(format!("/series/{drama}/{path}"))
            .acting_as(&bob)
            .json(json!({}))
            .await
            .assert_not_found();
    }
    queue.assert_pushed_where::<RunFollowUps>(
        |job| matches!(&job.steps[..], [FollowUp::SeriesStrm(scope)] if scope.ids == Some(vec![drama]) && scope.notify),
    );

    // Deleting takes the seasons and episodes with it
    app.delete(format!("/series/{drama}?to=index"))
        .acting_as(&alice)
        .await
        .assert_redirect_to("/series");
    let episodes = db::table("episodes").filter(col("series_id").eq(drama)).count().await?;
    assert_eq!(episodes, 0);
    app.delete("/series")
        .acting_as(&bob)
        .json(json!({"keys": keys}))
        .await
        .assert_redirect();
    assert_eq!(db::table("series").filter(col("id").eq(comedy)).count().await?, 1);
    app.delete("/series")
        .acting_as(&alice)
        .json(json!({"keys": keys}))
        .await
        .assert_redirect();
    assert_eq!(
        db::table("series").filter(col("user_id").eq(alice.id)).count().await?,
        0
    );
    Ok(())
}

#[laravel::test]
async fn probing_series_whose_episodes_all_have_probing_off_queues_nothing(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProbeVodStreams>();
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider").await?;
    let drama = series(&alice, provider, "Drama", Values::new()).await?;
    episode(&alice, provider, drama, Values::new().set("probe_enabled", false)).await?;

    // Neither the row nor the bulk action says probing started when nothing was queued
    for (path, body) in [
        (format!("/series/{drama}/probe"), json!({})),
        ("/series/probe".to_owned(), json!({"keys": [drama.to_string()]})),
    ] {
        let response = app.post(path).acting_as(&alice).from("/series").json(body).await;
        response.assert_redirect();
        app.get("/series")
            .acting_as(&alice)
            .with_cookies_from(&response)
            .await
            .assert_inertia()
            .flash("toast.message", "No episodes queued");
    }
    queue.assert_not_pushed::<ProbeVodStreams>();

    app.post("/series/enable-probing")
        .acting_as(&alice)
        .json(json!({"keys": [drama.to_string()]}))
        .await
        .assert_redirect();
    let response = app
        .post(format!("/series/{drama}/probe"))
        .acting_as(&alice)
        .from("/series")
        .json(json!({}))
        .await;
    app.get("/series")
        .acting_as(&alice)
        .with_cookies_from(&response)
        .await
        .assert_inertia()
        .flash("toast.message", "Stream probing started");
    queue.assert_pushed::<ProbeVodStreams>();
    Ok(())
}

#[laravel::test]
async fn editing_a_series(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessSeriesMetadata>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let provider = playlist(&alice, "Provider").await?;
    let backup_provider = playlist(&alice, "Backup").await?;
    let drama = series(
        &alice,
        provider,
        "Drama",
        Values::new()
            .set("release_date", "Aired 2019-05-03")
            .set("rating_5based", 4.5)
            .set("backdrop_path", json!(["https://images.test/one.jpg"])),
    )
    .await?;
    let backup = series(&alice, backup_provider, "Drama", Values::new()).await?;
    let pilot = episode(
        &alice,
        provider,
        drama,
        Values::new()
            .set("season", 1)
            .set("episode_num", 1)
            .set("enabled", true),
    )
    .await?;
    let backup_pilot = episode(
        &alice,
        backup_provider,
        backup,
        Values::new().set("season", 1).set("episode_num", 1),
    )
    .await?;
    let category = insert(
        "categories",
        Values::new()
            .set("name", "Dramas")
            .set("name_internal", "Dramas")
            .set("user_id", alice.id)
            .set("playlist_id", provider),
    )
    .await?;
    let elsewhere = insert(
        "categories",
        Values::new()
            .set("name", "Elsewhere")
            .set("name_internal", "Elsewhere")
            .set("user_id", alice.id)
            .set("playlist_id", backup_provider),
    )
    .await?;

    app.get(format!("/series/{drama}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("series/Edit")
        .equals("title", "Drama")
        .equals("form.values.release_date", "2019-05-03")
        .equals("form.values.rating_5based", 4)
        .equals("form.values.backdrop_path", json!(["https://images.test/one.jpg"]))
        .equals("form.values.failovers", json!([]));
    app.get(format!("/series/{drama}/edit"))
        .acting_as(&bob)
        .await
        .assert_not_found();

    // The failover search leaves out the series itself and the picked ones
    app.get(format!("/series/{drama}/failover-series?search=Dra"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json(json!([{"value": backup.to_string(), "label": "Drama [Backup]"}]));
    app.get(format!(
        "/series/{drama}/failover-series?search=Dra&failovers[]={backup}"
    ))
    .acting_as(&alice)
    .await
    .assert_json(json!([]));

    // A category of another playlist isn't offered, so it can't be saved
    app.put(format!("/series/{drama}"))
        .acting_as(&alice)
        .json(json!({"name": "Drama", "category_id": [elsewhere.to_string()]}))
        .await
        .assert_unprocessable();
    app.put(format!("/series/{drama}"))
        .acting_as(&alice)
        .json(json!({"name": "", "category_id": []}))
        .await
        .assert_unprocessable();
    app.put(format!("/series/{drama}"))
        .acting_as(&alice)
        .json(json!({"failovers": [drama.to_string()]}))
        .await
        .assert_unprocessable();

    app.put(format!("/series/{drama}"))
        .acting_as(&alice)
        .json(json!({
            "name": "Drama HD",
            "enabled": true,
            "category_id": [category.to_string()],
            "release_date": "2019-05-03",
            "rating_5based": 4,
            "genre": "",
            "backdrop_path": ["https://images.test/two.jpg", ""],
            "failovers": [backup.to_string()],
        }))
        .await
        .assert_redirect();
    assert_eq!(
        column::<String>("series", drama, "name").await?.as_deref(),
        Some("Drama HD")
    );
    assert_eq!(column::<i64>("series", drama, "category_id").await?, Some(category));
    // Shown as stored, so left alone
    assert_eq!(
        column::<String>("series", drama, "release_date").await?.as_deref(),
        Some("Aired 2019-05-03")
    );
    assert_eq!(column::<f64>("series", drama, "rating_5based").await?, Some(4.5));
    assert_eq!(
        column::<serde_json::Value>("series", drama, "backdrop_path").await?,
        Some(json!(["https://images.test/two.jpg"]))
    );
    // The failover's episodes are linked by season and episode number
    let linked = db::table("episode_failovers")
        .filter(col("episode_id").eq(pilot) & col("episode_failover_id").eq(backup_pilot))
        .count()
        .await?;
    assert_eq!(linked, 1);

    // Taking the failover out unlinks its episodes
    app.put(format!("/series/{drama}"))
        .acting_as(&alice)
        .json(json!({"failovers": []}))
        .await
        .assert_redirect();
    assert_eq!(
        db::table("series_failovers")
            .filter(col("series_id").eq(drama))
            .count()
            .await?,
        0
    );
    assert_eq!(
        db::table("episode_failovers")
            .filter(col("episode_id").eq(pilot))
            .count()
            .await?,
        0
    );

    app.post(format!("/series/{drama}/disable-episodes"))
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_redirect();
    assert_eq!(column::<bool>("episodes", pilot, "enabled").await?, Some(false));
    app.post(format!("/series/{drama}/fetch-metadata"))
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_redirect();
    queue.assert_pushed::<ProcessSeriesMetadata>();
    app.post(format!("/series/{drama}/enable-episodes"))
        .acting_as(&bob)
        .json(json!({}))
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn listing_a_series_episodes(app: Application) -> laravel::Result<()> {
    let queue = queue::fake()
        .only::<ProbeVodStreams>()
        .only::<ResolveAioStreamsEpisode>()
        .only::<NotifyAioStreamsResolutionComplete>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let provider = playlist(&alice, "Provider").await?;
    let drama = series(&alice, provider, "Drama", Values::new()).await?;
    let second = episode(
        &alice,
        provider,
        drama,
        Values::new()
            .set("season", 1)
            .set("episode_num", 2)
            .set("enabled", false)
            .set(
                "info",
                json!({"plot": "Then more.", "release_date": "2019-05-03", "duration": "00:45:00"}),
            ),
    )
    .await?;
    let first = episode(
        &alice,
        provider,
        drama,
        Values::new()
            .set("season", 1)
            .set("episode_num", 1)
            .set("aio_item_id", "aio-1")
            .set("is_custom", true)
            .set(
                "info",
                json!({"aiostreams": {"manual_keys": ["a"]}, "tmdb_id": 55, "bitrate": 4000}),
            )
            .set("probe_enabled", false),
    )
    .await?;
    let later = episode(
        &alice,
        provider,
        drama,
        Values::new().set("season", 2).set("episode_num", 1),
    )
    .await?;

    // By season, then number
    app.get(format!("/series/{drama}/edit"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 3)
        .equals("table.rows.0.key", first.to_string())
        .equals("table.rows.0.disabled", json!(["probe_enabled"]))
        .equals("table.rows.0.actions", json!(["play", "details", "rescan"]))
        .equals("table.rows.0.overrides.details.fields.0.input.facts.1.value", "55")
        .equals(
            "table.rows.0.overrides.details.fields.0.input.facts.1.url",
            "https://www.themoviedb.org/tv/episode/55",
        )
        .equals(
            "table.rows.0.overrides.details.fields.0.input.chips.0.label",
            "4000 kbps",
        )
        .equals("table.rows.2.actions", json!(["play", "details"]))
        .equals("table.rows.1.key", second.to_string())
        .equals("table.rows.1.cells.plot", "Then more.")
        .equals("table.rows.1.cells.release_date", "Released: May 3, 2019")
        .equals("table.rows.1.cells.duration", "00:45:00")
        .equals("table.rows.2.key", later.to_string());
    app.get(format!("/series/{drama}/edit?search=2"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 2);

    let keys = json!([first.to_string(), second.to_string(), later.to_string()]);
    app.post("/episodes/enable")
        .acting_as(&alice)
        .json(json!({"keys": keys}))
        .await
        .assert_redirect();
    assert_eq!(column::<bool>("episodes", second, "enabled").await?, Some(true));
    // Probing never turns on for an AIOStreams episode
    app.post("/episodes/enable-probing")
        .acting_as(&alice)
        .json(json!({"keys": keys}))
        .await
        .assert_redirect();
    assert_eq!(column::<bool>("episodes", first, "probe_enabled").await?, Some(false));
    app.put(format!("/episodes/{first}/flags"))
        .acting_as(&alice)
        .json(json!({"probe_enabled": true, "enabled": false}))
        .await
        .assert_redirect();
    assert_eq!(column::<bool>("episodes", first, "probe_enabled").await?, Some(false));
    assert_eq!(column::<bool>("episodes", first, "enabled").await?, Some(false));
    app.post("/episodes/probe")
        .acting_as(&alice)
        .json(json!({"keys": keys}))
        .await
        .assert_redirect();
    queue.assert_pushed::<ProbeVodStreams>();

    // Rescan drops the manual pick and resolves the AIOStreams episode again. The resolve's
    // unique lock lives in the shared Redis, where another test may hold it for the same id.
    CacheLock::force_release(&format!(
        "laravel_unique_job:App\\Jobs\\ResolveAioStreamsEpisode:resolve-aio-episode-{first}"
    ))
    .await;
    app.post(format!("/episodes/{first}/rescan"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    queue.assert_pushed::<ResolveAioStreamsEpisode>();
    queue.assert_pushed::<NotifyAioStreamsResolutionComplete>();
    assert_eq!(
        column::<String>("episodes", first, "aio_resolution_status")
            .await?
            .as_deref(),
        Some("pending")
    );
    let info: serde_json::Value = db::table("episodes")
        .filter(col("id").eq(first))
        .value("info")
        .await?
        .or_abort(404)?;
    assert_eq!(info["aiostreams"], json!({}));
    app.post(format!("/episodes/{second}/rescan"))
        .acting_as(&alice)
        .await
        .assert_not_found();

    // Not someone else's
    app.put(format!("/episodes/{second}/flags"))
        .acting_as(&bob)
        .json(json!({"enabled": false}))
        .await
        .assert_not_found();
    app.post("/episodes/disable")
        .acting_as(&bob)
        .json(json!({"keys": keys}))
        .await
        .assert_redirect();
    assert_eq!(column::<bool>("episodes", second, "enabled").await?, Some(true));
    Ok(())
}

#[laravel::test]
async fn caching_a_series_its_seasons_and_episodes(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<CacheNow>().only::<QueueCachedContentDownloads>();
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider").await?;
    let drama = series(&alice, provider, "Drama", Values::new()).await?;
    let empty = series(&alice, provider, "Empty", Values::new()).await?;
    let pilot = episode(
        &alice,
        provider,
        drama,
        Values::new()
            .set("season", 1)
            .set("episode_num", 1)
            .set("url", "http://provider.test/drama/1.mkv"),
    )
    .await?;
    episode(
        &alice,
        provider,
        drama,
        Values::new()
            .set("season", 2)
            .set("episode_num", 1)
            .set("url", "http://provider.test/drama/2.m3u8"),
    )
    .await?;

    // Nothing to cache while caching is off
    app.get("/series?sort=name&direction=asc")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals(
            "table.rows.0.actions",
            json!([
                "move",
                "fetch_tmdb_ids",
                "manual_tmdb_search",
                "process",
                "sync",
                "probe",
                "delete",
                "edit",
                "view"
            ]),
        );
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "enable_cache")
                    .set("payload", db::raw!("'true'::json")),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    app.get("/series?sort=name&direction=asc")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.rows.0.key", drama.to_string())
        .equals(
            "table.rows.0.actions",
            json!([
                "move",
                "fetch_tmdb_ids",
                "manual_tmdb_search",
                "process",
                "sync",
                "probe",
                "cache_seasons",
                "cache_all_episodes",
                "delete",
                "edit",
                "view"
            ]),
        )
        .equals(
            "table.rows.0.overrides.cache_seasons.fields.0.input.options.1.label",
            "Season 2 (1 episode)",
        )
        // A series without episodes can't be cached yet
        .equals("table.rows.1.key", empty.to_string())
        .equals("table.rows.1.disabled", json!(["cache_seasons", "cache_all_episodes"]));

    app.post(format!("/series/{drama}/cache-seasons"))
        .acting_as(&alice)
        .json(json!({"seasons": ["2"]}))
        .await
        .assert_redirect();
    queue.assert_pushed_where::<QueueCachedContentDownloads>(|job| {
        job.kind == "series" && job.ids == vec![drama] && job.seasons == Some(vec![2])
    });
    app.post(format!("/series/{drama}/cache-all"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    app.post("/series/cache-all")
        .acting_as(&alice)
        .json(json!({"keys": [drama.to_string(), empty.to_string()]}))
        .await
        .assert_redirect();
    queue.assert_pushed_times::<QueueCachedContentDownloads>(3);

    // The episodes: Cache Now only where the source can be cached (not a manifest)
    app.get(format!("/series/{drama}/edit"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.rows.0.actions", json!(["play", "details", "cache_now"]))
        .equals("table.rows.1.actions", json!(["play", "details"]))
        .equals("actions.1.name", "cache_seasons");
    app.post(format!("/episodes/{pilot}/cache-now"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    queue.assert_pushed_where::<CacheNow>(|job| job.kind == "episode" && job.id == pilot);
    app.post("/episodes/cache-now")
        .acting_as(&alice)
        .json(json!({"keys": [pilot.to_string()]}))
        .await
        .assert_redirect();
    queue.assert_pushed_where::<QueueCachedContentDownloads>(|job| job.kind == "episodes" && job.ids == vec![pilot]);

    let bob = user("bob@example.com").await?;
    app.post(format!("/episodes/{pilot}/cache-now"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn adding_series_from_a_provider_category(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<SyncXtreamSeries>();
    let _http = laravel::http::client::fake()
        .with(
            "http://203.0.113.10/player_api.php?*action=get_series_categories*",
            json!([
                {"category_id": "7", "category_name": "Drama | HD"},
                {"category_id": "8", "category_name": "Comedy"},
            ]),
        )
        .with(
            "http://203.0.113.10/player_api.php?*action=get_series&category_id=7*",
            json!([{"series_id": 101, "name": "The Show"}, {"series_id": 102, "name": "Other Show"}]),
        )
        .prevent_stray_requests();
    let alice = user("alice@example.com").await?;
    let provider = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid())
            .set("user_id", alice.id)
            .set("xtream", true)
            .set(
                "xtream_config",
                json!({"url": "http://203.0.113.10", "username": "u", "password": "p"}),
            ),
    )
    .await?;
    let plain = playlist(&alice, "M3U").await?;

    app.get(format!("/series/add/categories?playlist={provider}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("0.value", "7")
        .assert_json_path("0.label", "Drama | HD");
    app.get(format!("/series/add/series?playlist={provider}&category=7"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("1.value", "102")
        .assert_json_path("1.label", "Other Show");
    // A source that isn't Xtream lists nothing
    app.get(format!("/series/add/categories?playlist={plain}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json(json!([]));

    app.post("/series/add")
        .acting_as(&alice)
        .json(json!({"playlist": provider, "category": 7, "series": ["101"], "import_all": false}))
        .await
        .assert_redirect();
    let pushed = queue.pushed::<SyncXtreamSeries>();
    assert_eq!(pushed.len(), 1);
    let options = &pushed[0].options;
    assert_eq!(options.source_category_id, 7);
    assert_eq!(options.series, vec![json!("101")]);
    let (name, source_category): (String, i32) = (
        db::table("categories")
            .filter(col("id").eq(options.category_id))
            .value("name")
            .await?
            .or_abort(404)?,
        db::table("categories")
            .filter(col("id").eq(options.category_id))
            .value("source_category_id")
            .await?
            .or_abort(404)?,
    );
    assert_eq!((name.as_str(), source_category), ("Drama - HD", 7));

    // The category is reused, and a source that isn't Xtream is refused
    app.post("/series/add")
        .acting_as(&alice)
        .json(json!({"playlist": provider, "category": 7, "import_all": true}))
        .await
        .assert_redirect();
    assert_eq!(
        queue.pushed::<SyncXtreamSeries>()[1].options.category_id,
        options.category_id
    );
    app.post("/series/add")
        .acting_as(&alice)
        .json(json!({"playlist": plain, "category": 7}))
        .await
        .assert_invalid(&["playlist"]);
    Ok(())
}

#[laravel::test]
async fn a_series_folder_is_only_for_those_who_may_use_file_sync(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider").await?;
    let drama = series(&alice, provider, "Drama", Values::new()).await?;
    let folder = std::env::temp_dir().display().to_string();
    for (permissions, saved) in [
        (json!([]), None),
        (json!(["use_stream_file_sync"]), Some(folder.as_str())),
    ] {
        db::table("users")
            .filter(col("id").eq(alice.id))
            .update(Values::new().set("permissions", permissions))
            .await?;
        let alice = User::query()
            .filter(col("id").eq(alice.id))
            .first()
            .await?
            .or_abort(404)?;
        app.put(format!("/series/{drama}"))
            .acting_as(&alice)
            .json(json!({"name": "Drama", "sync_location": folder}))
            .await
            .assert_redirect();
        let location: Option<String> = db::table("series")
            .filter(col("id").eq(drama))
            .value::<Option<String>>("sync_location")
            .await?
            .flatten();
        assert_eq!(location.as_deref(), saved);
    }
    Ok(())
}
