//! VOD: the playlist tabs, the filters and search, the inline cells and switches, and the
//! header's metadata, .strm sync and release date sort actions, and the bulk actions.

use app::jobs::{CacheNow, ProbeVodStreams, ProcessVodMetadata, QueueCachedContentDownloads, RunFollowUps};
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

async fn vod(user: &User, playlist: i64, title: &str, values: Values) -> laravel::Result<i64> {
    insert(
        "channels",
        values
            .set("title", title)
            .set("name", title)
            .set("url", format!("http://provider.test/{title}.mkv"))
            .set("is_vod", true)
            .set("user_id", user.id)
            .set("playlist_id", playlist),
    )
    .await
}

async fn nullable<T: laravel::db::Decode + Send + 'static>(id: i64, name: &str) -> laravel::Result<Option<T>> {
    Ok(db::table("channels")
        .filter(col("id").eq(id))
        .value::<Option<T>>(name)
        .await?
        .flatten())
}

#[laravel::test]
async fn lists_the_vod_with_its_filters(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let first = playlist(&alice, "A Provider").await?;
    let second = playlist(&alice, "B Provider").await?;
    let heist = vod(
        &alice,
        first,
        "Heist",
        Values::new()
            .set("sort", 1)
            .set("enabled", true)
            .set(
                "info",
                json!({"plot": "A daring robbery.", "release_date": "2021-05-01", "tmdb_id": "42"}),
            )
            .set("movie_data", json!({"name": "Heist"})),
    )
    .await?;
    let recorded = vod(
        &alice,
        first,
        "Recorded",
        Values::new().set("sort", 2).set("is_custom", true).set("year", "1999"),
    )
    .await?;
    let other = vod(&alice, second, "Other", Values::new().set("sort", 3)).await?;
    // A live channel stays out, as do another user's
    insert(
        "channels",
        Values::new()
            .set("title", "Live")
            .set("user_id", alice.id)
            .set("playlist_id", first),
    )
    .await?;
    let theirs = playlist(&bob, "Bob's").await?;
    vod(&bob, theirs, "Theirs", Values::new()).await?;

    app.get("/vods")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("vods/Index")
        // Edit opens in a sheet over the list, View on its own page
        .equals("table.row_actions.2.name", "edit")
        .equals("table.row_actions.2.slide_over", true)
        .equals("table.row_actions.3.name", "view")
        .equals("table.row_actions.3.slide_over", false)
        .equals("table.tabs.0.badge", 3)
        .equals("table.tabs.1.label", "A Provider")
        .equals("table.tabs.1.badge", 2)
        .equals("table.pagination.total", 3)
        .equals("table.rows.0.key", heist.to_string())
        .equals("table.rows.0.descriptions.info", "A daring robbery.")
        .equals("table.rows.0.cells.has_metadata", "yes")
        .equals("table.rows.0.cells.has_tmdb_id", "yes")
        .equals("table.rows.0.tooltips.has_tmdb_id", "TMDB: 42")
        .equals("table.rows.0.cells.release_date", "2021-05-01")
        .equals("table.rows.1.cells.release_date", "1999")
        .equals("table.rows.1.cells.has_tmdb_id", "no");

    for (filter, expected) in [
        ("metadata=has_metadata".to_owned(), heist),
        (format!("tmdb=missing_tmdb_id&activeTab=playlist_{first}"), recorded),
        ("status=custom".to_owned(), recorded),
        (format!("activeTab=playlist_{second}"), other),
        ("search=heist".to_owned(), heist),
    ] {
        app.get(format!("/vods?{filter}"))
            .acting_as(&alice)
            .await
            .assert_inertia()
            .equals("table.pagination.total", 1)
            .equals("table.rows.0.key", expected.to_string());
    }
    app.get("/vods?sort=release_date&direction=desc")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.rows.0.key", heist.to_string());

    // A VOD's channel number is a whole number
    app.put(format!("/vods/{heist}/cells"))
        .acting_as(&alice)
        .json(json!({"channel": "12", "title_custom": "Heist HD"}))
        .await
        .assert_redirect();
    assert_eq!(nullable::<i32>(heist, "channel").await?, Some(12));
    assert_eq!(
        nullable::<String>(heist, "title_custom").await?.as_deref(),
        Some("Heist HD")
    );
    for invalid in [json!({"channel": "5.1"}), json!({"channel": "-1"})] {
        app.put(format!("/vods/{heist}/cells"))
            .acting_as(&alice)
            .json(invalid)
            .await
            .assert_unprocessable();
    }
    app.put(format!("/vods/{heist}/flags"))
        .acting_as(&alice)
        .json(json!({"enabled": false}))
        .await
        .assert_redirect();
    assert_eq!(nullable::<bool>(heist, "enabled").await?, Some(false));
    app.put(format!("/vods/{heist}/flags"))
        .acting_as(&bob)
        .json(json!({"enabled": true}))
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn running_the_header_actions(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessVodMetadata>().only::<RunFollowUps>();
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider").await?;
    let older = vod(
        &alice,
        provider,
        "Older",
        Values::new().set("year", "1990").set("sort", 1),
    )
    .await?;
    let newer = vod(
        &alice,
        provider,
        "Newer",
        Values::new().set("year", "2020").set("sort", 2),
    )
    .await?;

    app.post("/vods/process-metadata")
        .acting_as(&alice)
        .json(json!({"playlist": provider.to_string(), "overwrite_existing": true}))
        .await
        .assert_redirect();
    queue.assert_pushed::<ProcessVodMetadata>();
    app.post("/vods/sync-strm")
        .acting_as(&alice)
        .json(json!({"playlist": provider.to_string()}))
        .await
        .assert_redirect();
    queue.assert_pushed::<RunFollowUps>();

    app.post("/vods/sort-release-date")
        .acting_as(&alice)
        .json(json!({"playlist": provider.to_string(), "sort": "DESC"}))
        .await
        .assert_redirect();
    let first: i64 = db::table("channels")
        .filter(col("playlist_id").eq(provider))
        .order_by(col("sort").asc())
        .value("id")
        .await?
        .or_abort(404)?;
    assert_eq!(first, newer);
    let _ = older;

    // Another user's playlist isn't found
    let bob = user("bob@example.com").await?;
    app.post("/vods/sync-strm")
        .acting_as(&bob)
        .json(json!({"playlist": provider.to_string()}))
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn running_the_bulk_actions(app: Application) -> laravel::Result<()> {
    let queue = queue::fake()
        .only::<ProbeVodStreams>()
        .only::<ProcessVodMetadata>()
        .only::<RunFollowUps>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let provider = playlist(&alice, "Provider").await?;
    let heist = vod(&alice, provider, "Heist", Values::new().set("sort", 2)).await?;
    let caper = vod(&alice, provider, "Caper", Values::new().set("sort", 1)).await?;
    let theirs = vod(&bob, playlist(&bob, "Bob's").await?, "Theirs", Values::new()).await?;
    let keys = json!([heist.to_string(), caper.to_string(), theirs.to_string()]);
    let post = |path: &str, body: serde_json::Value| {
        app.post(format!("/vods/{path}"))
            .acting_as(&alice)
            .from("/vods")
            .json(body)
    };

    app.get("/vods")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("table.bulk_actions.2.label", "VOD Metadata");

    // Only the user's VOD change
    post("enable", json!({"keys": keys})).await.assert_redirect_to("/vods");
    assert_eq!(nullable::<bool>(heist, "enabled").await?, Some(true));
    assert_eq!(nullable::<bool>(theirs, "enabled").await?, Some(false));

    // Renumbered in sort order, from zero up for VOD
    post("recount", json!({"keys": keys, "start": 5}))
        .await
        .assert_redirect();
    assert_eq!(nullable::<i32>(caper, "channel").await?, Some(5));
    assert_eq!(nullable::<i32>(heist, "channel").await?, Some(6));

    // Only VOD groups are offered
    insert(
        "groups",
        Values::new()
            .set("name", "Live Group")
            .set("name_internal", "Live Group")
            .set("type", "live")
            .set("user_id", alice.id)
            .set("playlist_id", provider),
    )
    .await?;
    let group = insert(
        "groups",
        Values::new()
            .set("name", "Movies")
            .set("name_internal", "Movies")
            .set("type", "vod")
            .set("user_id", alice.id)
            .set("playlist_id", provider),
    )
    .await?;
    app.get(format!("/vods/move-groups?playlist={provider}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("0.label", "Movies");
    post(
        "move",
        json!({"keys": keys, "playlist": provider.to_string(), "group": group.to_string()}),
    )
    .await
    .assert_redirect();
    assert_eq!(nullable::<i64>(heist, "group_id").await?, Some(group));

    post("probe", json!({"keys": keys})).await.assert_redirect();
    queue.assert_pushed_where::<ProbeVodStreams>(|job| {
        job.options.channel_ids.as_deref() == Some(&[heist, caper][..]) && !job.options.only_unprobed
    });
    post(
        "process-metadata-selected",
        json!({"keys": keys, "overwrite_existing": true}),
    )
    .await
    .assert_redirect();
    queue.assert_pushed_where::<ProcessVodMetadata>(|job| {
        job.channel_ids.as_deref() == Some(&[heist, caper][..]) && job.force
    });
    post("sync-strm-selected", json!({"keys": keys}))
        .await
        .assert_redirect();
    queue.assert_pushed::<RunFollowUps>();

    // Deleted, but not another user's
    app.delete("/vods")
        .acting_as(&alice)
        .from("/vods")
        .json(json!({"keys": keys}))
        .await
        .assert_redirect();
    let left: Vec<i64> = db::table("channels").order_by(col("id").asc()).pluck("id").await?;
    assert_eq!(left, vec![theirs]);
    Ok(())
}

#[laravel::test]
async fn running_the_row_actions(app: Application) -> laravel::Result<()> {
    let queue = queue::fake()
        .only::<ProbeVodStreams>()
        .only::<ProcessVodMetadata>()
        .only::<RunFollowUps>();
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider").await?;
    let heist = vod(&alice, provider, "Heist", Values::new().set("probe_enabled", true)).await?;
    let caper = vod(&alice, provider, "Caper", Values::new().set("probe_enabled", false)).await?;

    // Probe Stream only while probing is on
    app.get("/vods?sort=title&direction=asc")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("table.rows.0.key", caper.to_string())
        .equals(
            "table.rows.0.actions",
            json!([
                "fetch_tmdb_ids",
                "manual_tmdb_search",
                "process_vod",
                "sync",
                "play",
                "delete",
                "edit",
                "view"
            ]),
        )
        .equals(
            "table.rows.1.actions",
            json!([
                "fetch_tmdb_ids",
                "manual_tmdb_search",
                "process_vod",
                "sync",
                "probe",
                "play",
                "delete",
                "edit",
                "view"
            ]),
        );

    app.post(format!("/vods/{heist}/process-metadata"))
        .acting_as(&alice)
        .json(json!({"overwrite_existing": true}))
        .await
        .assert_redirect();
    queue
        .assert_pushed_where::<ProcessVodMetadata>(|job| job.channel_ids.as_deref() == Some(&[heist][..]) && job.force);
    app.post(format!("/vods/{heist}/probe"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    queue.assert_pushed_where::<ProbeVodStreams>(|job| job.options.channel_ids.as_deref() == Some(&[heist][..]));
    app.post(format!("/vods/{heist}/sync-strm"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    queue.assert_pushed::<RunFollowUps>();

    // Another user's VOD isn't found
    let bob = user("bob@example.com").await?;
    app.delete(format!("/vods/{heist}"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    app.delete(format!("/vods/{heist}"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    let left: Vec<i64> = db::table("channels").pluck("id").await?;
    assert_eq!(left, vec![caper]);
    Ok(())
}

#[laravel::test]
async fn creating_and_editing_a_vod(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider").await?;
    let group = |name: &str, kind: &str| {
        insert(
            "groups",
            Values::new()
                .set("name", name)
                .set("name_internal", name)
                .set("type", kind)
                .set("user_id", alice.id)
                .set("playlist_id", provider),
        )
    };
    let movies = group("Movies", "vod").await?;
    let live = group("News", "live").await?;

    app.get("/vods/create")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("channels/Edit")
        .equals("form.url", "/vods");
    app.get(format!("/vods/create/groups?playlist_id={provider}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("0.label", "Movies");

    // A live group isn't a VOD's
    app.post("/vods")
        .acting_as(&alice)
        .json(json!({"playlist_id": provider.to_string(), "title": "Heist", "group_id": live.to_string(), "logo_type": "channel"}))
        .await
        .assert_unprocessable();
    app.post("/vods")
        .acting_as(&alice)
        .json(json!({
            "playlist_id": provider.to_string(),
            "title": "Heist",
            "group_id": movies.to_string(),
            "logo_type": "channel",
            "channel": "7",
            "year": 2021,
            "rating": "8.7",
            "info_plot": "A daring robbery.",
            "info_tmdb_id": 42,
            "info_backdrop_path": ["https://example.com/a.jpg", ""],
        }))
        .await
        .assert_redirect();
    let heist: i64 = db::table("channels").value("id").await?.or_abort(404)?;
    assert_eq!(nullable::<bool>(heist, "is_vod").await?, Some(true));
    assert_eq!(nullable::<bool>(heist, "is_custom").await?, Some(true));
    assert_eq!(nullable::<String>(heist, "group").await?.as_deref(), Some("Movies"));
    assert_eq!(nullable::<String>(heist, "year").await?.as_deref(), Some("2021"));
    assert_eq!(nullable::<i32>(heist, "channel").await?, Some(7));
    let info: serde_json::Value = nullable(heist, "info").await?.or_abort(404)?;
    assert_eq!(info["plot"], "A daring robbery.");
    assert_eq!(info["tmdb_id"], 42);
    assert_eq!(info["backdrop_path"], json!(["https://example.com/a.jpg"]));

    app.get(format!("/vods/{heist}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.info_plot", "A daring robbery.")
        .equals("form.values.year", 2021)
        .equals("form.values.rating", "8.7");

    // The metadata merges into `info`, keeping keys the form doesn't edit
    db::table("channels")
        .filter(col("id").eq(heist))
        .update(Values::new().set("info", json!({"plot": "Old", "cover": "keep.jpg"})))
        .await?;
    app.put(format!("/vods/{heist}"))
        .acting_as(&alice)
        .json(json!({"logo_type": "channel", "info_plot": "New plot.", "rating_5based": "4.5"}))
        .await
        .assert_redirect();
    let info: serde_json::Value = nullable(heist, "info").await?.or_abort(404)?;
    assert_eq!(info, json!({"plot": "New plot.", "cover": "keep.jpg"}));
    assert_eq!(nullable::<f64>(heist, "rating_5based").await?, Some(4.5));
    app.put(format!("/vods/{heist}"))
        .acting_as(&alice)
        .json(json!({"logo_type": "channel", "rating": "11"}))
        .await
        .assert_unprocessable();

    // The folder its .strm file goes to is only for those who may use file sync
    let save = |location: &'static str| {
        app.put(format!("/vods/{heist}"))
            .acting_as(&alice)
            .json(json!({"logo_type": "channel", "sync_location": location}))
    };
    save("/elsewhere").await.assert_redirect();
    assert_eq!(nullable::<String>(heist, "sync_location").await?, None);
    db::table("users")
        .filter(col("id").eq(alice.id))
        .update(Values::new().set("permissions", json!(["use_stream_file_sync"])))
        .await?;
    let alice = User::query()
        .filter(col("id").eq(alice.id))
        .first()
        .await?
        .or_abort(404)?;
    let folder = std::env::temp_dir().display().to_string();
    app.put(format!("/vods/{heist}"))
        .acting_as(&alice)
        .json(json!({"logo_type": "channel", "sync_location": folder}))
        .await
        .assert_redirect();
    assert_eq!(
        nullable::<String>(heist, "sync_location").await?.as_deref(),
        Some(folder.as_str())
    );

    // A live channel isn't edited as a VOD
    let channel = insert(
        "channels",
        Values::new()
            .set("title", "Live")
            .set("user_id", alice.id)
            .set("playlist_id", provider),
    )
    .await?;
    app.get(format!("/vods/{channel}/edit"))
        .acting_as(&alice)
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn caching_a_vod_now(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<CacheNow>().only::<QueueCachedContentDownloads>();
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider").await?;
    let heist = vod(&alice, provider, "Heist", Values::new().set("probe_enabled", false)).await?;
    let caper = vod(&alice, provider, "Caper", Values::new().set("probe_enabled", false)).await?;

    // Offered only while caching is on
    app.get("/vods?sort=title&direction=asc")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals(
            "table.rows.0.actions",
            json!([
                "fetch_tmdb_ids",
                "manual_tmdb_search",
                "process_vod",
                "sync",
                "play",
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
    app.get("/vods?sort=title&direction=asc")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals(
            "table.rows.0.actions",
            json!(["fetch_tmdb_ids", "manual_tmdb_search", "process_vod", "sync", "cache_now", "play", "delete", "edit", "view"]),
        )
        .equals("table.rows.0.overrides.cache_now.confirm.description", "Dispatch a background job to download \"Caper\" to local storage for offline playback, or add it to Radarr if Radarr is set up for caching.");

    app.post(format!("/vods/{heist}/cache-now"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    queue.assert_pushed_where::<CacheNow>(|job| job.kind == "vod" && job.id == heist && job.user_id == alice.id);
    app.post("/vods/cache-now")
        .acting_as(&alice)
        .json(json!({"keys": [heist.to_string(), caper.to_string()]}))
        .await
        .assert_redirect();
    queue.assert_pushed_where::<QueueCachedContentDownloads>(|job| job.kind == "vod" && job.ids == vec![heist, caper]);

    // Not another user's
    let bob = user("bob@example.com").await?;
    app.post(format!("/vods/{heist}/cache-now"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn searching_tmdb_by_hand_and_applying_a_pick(app: Application) -> laravel::Result<()> {
    use laravel::http::client;

    let alice = user("alice@example.com").await?;
    let source = playlist(&alice, "My Provider").await?;
    let movie = vod(&alice, source, "The Matrix", Values::new()).await?;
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
                    .set("payload", db::raw!("'\"test-key\"'::json")),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    let matrix = json!({
        "id": 603, "title": "The Matrix", "original_title": "The Matrix", "release_date": "1999-03-30",
        "overview": "A hacker learns the truth.", "poster_path": "/matrix.jpg", "vote_average": 8.2,
        "imdb_id": "tt0133093", "external_ids": {"imdb_id": "tt0133093"},
    });
    let _http = client::fake()
        .with("*/movie/603*", matrix.clone())
        .with(
            "*/search/movie*",
            json!({"results": [
                {"id": 604, "title": "The Matrix Reloaded", "release_date": "2003-05-15"},
                {"id": 603, "title": "The Matrix", "release_date": "1999-03-30"},
            ]}),
        )
        .with("*", json!({}))
        .prevent_stray_requests();

    // A bare number is looked up and searched by title, the match first and not repeated
    let found = app
        .get("/tmdb/search?kind=movie&query=603")
        .acting_as(&alice)
        .await
        .json();
    let ids: Vec<i64> = found
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["id"].as_i64())
        .collect();
    assert_eq!(ids, vec![603, 604]);
    assert_eq!(found[0]["year"], "1999");
    // "tmdb:603" is only looked up, and a series link finds nothing in a movie search
    let only = app
        .get("/tmdb/search?kind=movie&query=tmdb%3A603")
        .acting_as(&alice)
        .await
        .json();
    assert_eq!(only.as_array().map(Vec::len), Some(1));
    let other = app
        .get("/tmdb/search?kind=movie&query=https%3A%2F%2Fwww.themoviedb.org%2Ftv%2F1399")
        .acting_as(&alice)
        .await
        .json();
    assert_eq!(other, json!([]));

    app.post(format!("/vods/{movie}/manual-tmdb"))
        .acting_as(&alice)
        .json(json!({"tmdb_id": 603}))
        .await
        .assert_redirect();
    let info: Option<serde_json::Value> = nullable(movie, "info").await?;
    assert_eq!(info.as_ref().map(|info| info["tmdb_id"].clone()), Some(json!(603)));
    Ok(())
}

/// The page's Find & Replace offers the movie metadata the bulk action does (the panel's
/// `ListVod` header), not the live channels' logo and URL.
#[laravel::test]
async fn the_header_find_and_replace_offers_the_movie_metadata(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    playlist(&alice, "Provider").await?;
    app.get("/vods")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .satisfies("table.header_actions", |actions: serde_json::Value| {
            let text = actions.to_string();
            text.contains("info->description") && text.contains("info->genre")
        });
    Ok(())
}
