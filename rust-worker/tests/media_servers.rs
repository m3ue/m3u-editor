//! Media Servers: the list, its Enabled switch, and the sync, reset, flush, cleanup and delete
//! actions.

use app::jobs::StartMediaServerSync;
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

async fn server(user: &User, name: &str, kind: &str, values: Values) -> laravel::Result<i64> {
    insert(
        "media_server_integrations",
        values.set("name", name).set("type", kind).set("user_id", user.id),
    )
    .await
}

async fn series(user: &User, playlist: i64, values: Values) -> laravel::Result<i64> {
    insert(
        "series",
        values
            .set("name", "Show")
            .set("import_batch_no", "batch")
            .set("user_id", user.id)
            .set("playlist_id", playlist),
    )
    .await
}

async fn season(user: &User, playlist: i64, series: i64, number: i32) -> laravel::Result<i64> {
    insert(
        "seasons",
        Values::new()
            .set("name", format!("Season {number}"))
            .set("season_number", number)
            .set("import_batch_no", "batch")
            .set("user_id", user.id)
            .set("playlist_id", playlist)
            .set("series_id", series),
    )
    .await
}

async fn episode(user: &User, playlist: i64, series: i64, season: i64) -> laravel::Result<i64> {
    insert(
        "episodes",
        Values::new()
            .set("title", "Episode")
            .set("import_batch_no", "batch")
            .set("user_id", user.id)
            .set("playlist_id", playlist)
            .set("series_id", series)
            .set("season_id", season),
    )
    .await
}

async fn value<T: laravel::db::Decode + Send + 'static>(table: &str, id: i64, name: &str) -> laravel::Result<T> {
    db::table(table)
        .filter(col("id").eq(id))
        .value::<T>(name)
        .await?
        .or_abort(404)
}

async fn exists(table: &str, id: i64) -> laravel::Result<bool> {
    db::table(table).filter(col("id").eq(id)).exists().await
}

#[laravel::test]
async fn lists_the_users_media_servers(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let library = playlist(&alice, "Library").await?;
    let jellyfin = server(
        &alice,
        "Den",
        "jellyfin",
        Values::new()
            .set("host", "10.0.0.5")
            .set("port", 8096)
            .set("playlist_id", library)
            .set("status", "processing")
            .set(
                "available_libraries",
                json!([{"id": "a", "name": "Movies"}, {"id": "b", "name": "Shows"}]),
            )
            .set("selected_library_ids", json!(["b"])),
    )
    .await?;
    server(
        &alice,
        "Addon",
        "aiostreams",
        Values::new()
            .set("manifest_url", "https://aio.example.com:8443/abc/manifest.json")
            .set("aiostreams_catalogs", json!([{"id": 1}, {"id": 2}, {"id": 3}]))
            .set("aiostreams_enable_all_catalogs", false)
            .set("aiostreams_selected_catalog_ids", json!([1])),
    )
    .await?;
    server(&bob, "Theirs", "plex", Values::new()).await?;
    insert(
        "channels",
        Values::new()
            .set("user_id", alice.id)
            .set("playlist_id", library)
            .set("enabled", true)
            .set("is_vod", true),
    )
    .await?;
    series(&alice, library, Values::new()).await?;

    app.get("/media-server-integrations?sort=name&direction=desc")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("media-server-integrations/Index")
        .equals("table.pagination.total", 2)
        .equals("table.poll", 3)
        .equals("table.rows.0.key", jellyfin.to_string())
        .equals("table.rows.0.cells.type", "Jellyfin (and compatible APIs)")
        .equals("table.rows.0.cells.host", "10.0.0.5:8096")
        .equals("table.rows.0.cells.libraries", "Shows")
        .equals("table.rows.0.cells.status", "Processing")
        .equals("table.rows.0.cells.channels_count", 1)
        .equals("table.rows.0.descriptions.channels_count", "Active: 1")
        .equals("table.rows.0.cells.series_count", 1)
        .equals("table.rows.0.descriptions.series_count", "Active: 0")
        .equals("table.rows.0.descriptions.name", "Playlist: Library")
        .satisfies("table.rows.0.disabled", |disabled: Vec<String>| {
            disabled.contains(&"sync".to_owned())
        })
        .satisfies("table.rows.0.actions", |actions: Vec<String>| {
            actions.contains(&"flush".to_owned()) && !actions.contains(&"browse".to_owned())
        })
        .equals("table.rows.1.cells.host", "https://aio.example.com:8443")
        .equals("table.rows.1.cells.libraries", "1 of 3 catalogs")
        .satisfies("table.rows.1.actions", |actions: Vec<String>| {
            actions.contains(&"browse".to_owned()) && !actions.contains(&"flush".to_owned())
        });
    app.get("/media-server-integrations?type=plex")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 0);

    // The Enabled switch, on the user's own only
    app.put(format!("/media-server-integrations/{jellyfin}/flags"))
        .acting_as(&alice)
        .json(json!({"enabled": false}))
        .await
        .assert_redirect();
    assert!(!value::<bool>("media_server_integrations", jellyfin, "enabled").await?);
    app.put(format!("/media-server-integrations/{jellyfin}/flags"))
        .acting_as(&bob)
        .json(json!({"enabled": true}))
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn syncing_resetting_and_flushing(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<StartMediaServerSync>();
    let alice = user("alice@example.com").await?;
    let library = playlist(&alice, "Library").await?;
    let den = server(
        &alice,
        "Den",
        "emby",
        Values::new()
            .set("playlist_id", library)
            .set("status", "failed")
            .set("progress", 40)
            .set("total_movies", 9),
    )
    .await?;
    let show = series(&alice, library, Values::new()).await?;

    app.post(format!("/media-server-integrations/{den}/sync"))
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_redirect();
    assert_eq!(
        value::<String>("media_server_integrations", den, "status").await?,
        "processing"
    );
    assert_eq!(value::<i32>("media_server_integrations", den, "progress").await?, 0);
    queue.assert_pushed_where::<StartMediaServerSync>(|job| job.integration_id == den);

    app.post("/media-server-integrations/reset")
        .acting_as(&alice)
        .json(json!({"keys": [den.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(
        value::<String>("media_server_integrations", den, "status").await?,
        "idle"
    );
    assert_eq!(value::<i32>("media_server_integrations", den, "total_movies").await?, 0);

    app.post(format!("/media-server-integrations/{den}/flush"))
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_redirect();
    assert!(!exists("series", show).await?);
    assert_eq!(queue.pushed::<StartMediaServerSync>().len(), 2);

    // Deleting it takes its playlist too
    app.delete(format!("/media-server-integrations/{den}"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    assert!(!exists("media_server_integrations", den).await?);
    assert!(!exists("playlists", library).await?);
    Ok(())
}

#[laravel::test]
async fn cleaning_up_duplicate_series(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let library = playlist(&alice, "Library").await?;
    let den = server(&alice, "Den", "jellyfin", Values::new().set("playlist_id", library)).await?;
    let crc = i64::from(app::support::hash::crc32(format!("media-server-{den}-abc").as_bytes()));
    let keeper = series(
        &alice,
        library,
        Values::new()
            .set("source_series_id", crc)
            .set("metadata", json!({"media_server_id": "abc"})),
    )
    .await?;
    let old = series(
        &alice,
        library,
        Values::new()
            .set("source_series_id", 12345)
            .set("metadata", json!({"media_server_id": "abc"})),
    )
    .await?;
    let kept_one = season(&alice, library, keeper, 1).await?;
    let old_one = season(&alice, library, old, 1).await?;
    let old_two = season(&alice, library, old, 2).await?;
    let first = episode(&alice, library, old, old_one).await?;
    let second = episode(&alice, library, old, old_two).await?;

    app.post(format!("/media-server-integrations/{den}/cleanup-duplicates"))
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_redirect();
    assert!(!exists("series", old).await?);
    assert!(!exists("seasons", old_one).await?);
    // Season 2 moved over; the episodes follow their seasons
    assert_eq!(value::<i64>("seasons", old_two, "series_id").await?, keeper);
    assert_eq!(value::<i64>("episodes", first, "season_id").await?, kept_one);
    assert_eq!(value::<i64>("episodes", first, "series_id").await?, keeper);
    assert_eq!(value::<i64>("episodes", second, "season_id").await?, old_two);
    Ok(())
}

#[laravel::test]
async fn testing_a_connection_and_refreshing_libraries(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let folder = std::env::temp_dir().join(format!("m3ue-media-{}", laravel::str::uuid()));
    std::fs::create_dir_all(&folder).map_err(|error| laravel::Error::msg(error.to_string()))?;
    for file in ["One (2001).mkv", "Two (2002).mp4", "notes.txt"] {
        std::fs::write(folder.join(file), b"").map_err(|error| laravel::Error::msg(error.to_string()))?;
    }
    let path = folder.to_string_lossy().to_string();
    let missing = format!("{path}-missing");
    let den = server(
        &alice,
        "Den",
        "local",
        Values::new()
            .set(
                "local_media_paths",
                json!([
                    {"path": path, "name": "Films", "type": "movies"},
                    {"path": missing, "type": "tvshows"},
                ]),
            )
            .set("selected_library_ids", json!(["gone", app::support::hash::md5(&path)])),
    )
    .await?;

    app.post(format!("/media-server-integrations/{den}/test"))
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_redirect();
    let libraries: serde_json::Value = value("media_server_integrations", den, "available_libraries").await?;
    assert_eq!(
        libraries,
        json!([{"id": app::support::hash::md5(&path), "name": "Films", "type": "movies", "item_count": 2, "path": path}])
    );

    app.post(format!("/media-server-integrations/{den}/refresh-libraries"))
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_redirect();
    let selected: serde_json::Value = value("media_server_integrations", den, "selected_library_ids").await?;
    assert_eq!(selected, json!([app::support::hash::md5(&path)]));

    // A server with nothing configured fails its test, and keeps its libraries
    let empty = server(&alice, "Empty", "local", Values::new()).await?;
    app.post(format!("/media-server-integrations/{empty}/test"))
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_redirect();
    assert!(
        db::table("media_server_integrations")
            .filter(col("id").eq(empty))
            .value::<Option<serde_json::Value>>("available_libraries")
            .await?
            .flatten()
            .is_none()
    );
    let _ = std::fs::remove_dir_all(&folder);
    Ok(())
}
