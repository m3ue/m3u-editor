//! Media Servers: the list, its Enabled switch, and the sync, reset, flush, cleanup and delete
//! actions.

use app::jobs::{ResolveAioStreamsChannel, ResolveAioStreamsEpisode, StartMediaServerSync};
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
                // Media Servers are for users who may use integrations
                .set("permissions", json!(["use_integrations"]))
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

/// Local Media reads this server's own folders, so only an admin's may.
async fn admin(email: &str) -> laravel::Result<User> {
    let user = user(email).await?;
    db::table("users")
        .filter(col("id").eq(user.id))
        .update(Values::new().set("is_admin", true))
        .await?;
    User::query().filter(col("id").eq(user.id)).first().await?.or_abort(404)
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
    let alice = admin("alice@example.com").await?;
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

/// The edit page a test's redirect goes back to, with what it flashed.
async fn page_after(
    app: &Application,
    user: &User,
    id: i64,
    response: &laravel::testing::TestResponse,
) -> laravel::inertia::AssertablePage {
    response.assert_redirect();
    app.get(format!("/media-server-integrations/{id}/edit"))
        .acting_as(user)
        .with_cookies_from(response)
        .await
        .assert_ok()
        .assert_inertia()
}

#[laravel::test]
async fn editing_a_media_server(app: Application) -> laravel::Result<()> {
    // The Requests tab is for users who may use integrations, as every user here may
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let library = playlist(&alice, "Library").await?;
    let den = server(
        &alice,
        "Den",
        "emby",
        Values::new()
            .set("playlist_id", library)
            .set("host", "10.0.0.2")
            .set("api_key", "stored-key")
            .set(
                "available_libraries",
                json!([{"id": "7", "name": "Films", "type": "movies", "item_count": 3}]),
            )
            .set("selected_library_ids", json!(["7"])),
    )
    .await?;

    app.get(format!("/media-server-integrations/{den}/edit"))
        .acting_as(&bob)
        .await
        .assert_status(404);
    app.get(format!("/media-server-integrations/{den}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("media-server-integrations/Edit")
        .equals("form.url", format!("/media-server-integrations/{den}"))
        .equals("form.values.port", "8096")
        .equals("form.values.selected_library_ids", json!(["7"]))
        .equals("form.values.library_choices.0.label", "Films [Movies] (3 items)");

    // A server that imports needs a library picked
    app.put(format!("/media-server-integrations/{den}"))
        .acting_as(&alice)
        .json(json!({
            "name": "Den", "host": "10.0.0.2", "port": 8096, "ssl": false, "api_key": "",
            "auth_method": "api_key", "enabled": true, "import_movies": true, "import_series": false,
            "available_libraries": [{"id": "7"}], "selected_library_ids": [],
        }))
        .await
        .assert_invalid(&["selected_library_ids"]);

    // A blank API key keeps the stored one
    app.put(format!("/media-server-integrations/{den}"))
        .acting_as(&alice)
        .json(json!({
            "name": "Den Server", "host": "10.0.0.3", "port": 8920, "ssl": true, "api_key": "",
            "auth_method": "api_key", "enabled": true, "import_movies": true, "import_series": true,
            "genre_handling": "all", "available_libraries": [{"id": "7"}], "selected_library_ids": ["7"],
            "auto_sync": false, "sync_interval": "0 0 * * *", "request_enabled": true,
        }))
        .await
        .assert_redirect();
    assert_eq!(
        value::<String>("media_server_integrations", den, "name").await?,
        "Den Server"
    );
    assert_eq!(value::<i32>("media_server_integrations", den, "port").await?, 8920);
    assert_eq!(
        value::<String>("media_server_integrations", den, "api_key").await?,
        "stored-key"
    );
    assert_eq!(
        value::<String>("media_server_integrations", den, "genre_handling").await?,
        "all"
    );
    assert_eq!(
        value::<String>("media_server_integrations", den, "sync_interval").await?,
        "0 0 * * *"
    );
    // An API key login has no server user
    assert!(
        db::table("media_server_integrations")
            .filter(col("id").eq(den) & col("server_username").is_null())
            .exists()
            .await?
    );
    assert_eq!(
        db::table("playlist_request_settings")
            .filter(col("playlist_id").eq(library))
            .value::<bool>("enabled")
            .await?,
        Some(true)
    );

    // A user sign-in needs a password the first time, and saves nothing without one
    let response = app
        .put(format!("/media-server-integrations/{den}"))
        .acting_as(&alice)
        .from(&format!("/media-server-integrations/{den}/edit"))
        .json(json!({
            "name": "Den Server", "host": "10.0.0.3", "port": 8920, "auth_method": "user",
            "server_username": "viewer", "server_password": "", "enabled": false,
        }))
        .await;
    page_after(&app, &alice, den, &response)
        .await
        .flash("toast.message", "Sign In Failed")
        .flash("toast.description", "Enter the password to sign in.");
    assert_eq!(
        value::<String>("media_server_integrations", den, "auth_method").await?,
        "api_key"
    );
    assert!(value::<bool>("media_server_integrations", den, "enabled").await?);
    Ok(())
}

#[laravel::test]
async fn creating_a_media_server_starts_its_sync(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<StartMediaServerSync>();
    let alice = admin("alice@example.com").await?;
    let folder = std::env::temp_dir().join(format!("m3ue-media-{}", laravel::str::uuid()));
    std::fs::create_dir_all(&folder).map_err(|error| laravel::Error::msg(error.to_string()))?;
    std::fs::write(folder.join("One (2001).mkv"), b"").map_err(|error| laravel::Error::msg(error.to_string()))?;
    let path = folder.to_string_lossy().to_string();

    app.get("/media-server-integrations/create")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("media-server-integrations/Edit")
        .equals("form.url", "/media-server-integrations")
        .equals("form.values.type", "emby");

    // Scan & Discover picks every path it finds
    let response = app
        .post("/media-server-integrations/create/scan-local")
        .acting_as(&alice)
        .from("/media-server-integrations/create")
        .json(json!({"type": "local", "local_media_paths": [{"name": "Films", "path": path, "type": "movies"}]}))
        .await;
    response.assert_redirect();
    let page = app
        .get("/media-server-integrations/create")
        .acting_as(&alice)
        .with_cookies_from(&response)
        .await
        .assert_inertia();
    page.flash("toast.message", "Scan Complete").flash(
        "form_state.selected_library_ids",
        json!([app::support::hash::md5(&path)]),
    );

    // An emby server needs its API key
    app.post("/media-server-integrations")
        .acting_as(&alice)
        .json(json!({"name": "Den", "type": "emby", "host": "10.0.0.2", "port": 8096, "enabled": true, "import_movies": false, "import_series": false}))
        .await
        .assert_invalid(&["api_key"]);

    app.post("/media-server-integrations")
        .acting_as(&alice)
        .json(json!({
            "name": "Films", "type": "local", "enabled": true, "import_movies": true, "import_series": true,
            "local_media_paths": [{"name": "Films", "path": path, "type": "movies"}],
            "scan_recursive": true, "video_extensions": ["mkv"],
        }))
        .await
        .assert_redirect();
    let created: i64 = db::table("media_server_integrations")
        .filter(col("name").eq("Films"))
        .value::<i64>("id")
        .await?
        .or_abort(404)?;
    assert_eq!(
        value::<String>("media_server_integrations", created, "status").await?,
        "processing"
    );
    assert_eq!(value::<i32>("media_server_integrations", created, "port").await?, 0);
    assert_eq!(
        value::<i64>("media_server_integrations", created, "user_id").await?,
        alice.id
    );
    queue.assert_pushed_where::<StartMediaServerSync>(|job| job.integration_id == created);
    let _ = std::fs::remove_dir_all(&folder);
    Ok(())
}

fn app_with_redis_sessions() -> Application {
    app::testing::configure()
        .with_config(|config, _| config.session.driver = laravel::config::session::Driver::Redis)
        .create()
}

// Issue #1954: a server's discovered libraries outgrew the cookie session, and the browser
// dropped the redirect's toast and form state
#[laravel::test(app = app_with_redis_sessions)]
async fn discovered_libraries_survive_the_redirect_past_a_cookies_size(app: Application) -> laravel::Result<()> {
    let alice = admin("alice@example.com").await?;
    let root = std::env::temp_dir().join(format!("m3ue-media-{}", laravel::str::uuid()));
    let paths: Vec<String> = (0..40)
        .map(|index| {
            let folder = root.join(format!("a fairly long library folder name number {index}"));
            std::fs::create_dir_all(&folder).map_err(|error| laravel::Error::msg(error.to_string()))?;
            Ok(folder.to_string_lossy().to_string())
        })
        .collect::<laravel::Result<_>>()?;
    let local_media_paths: Vec<_> = paths
        .iter()
        .map(|path| json!({"path": path, "type": "movies"}))
        .collect();

    let response = app
        .post("/media-server-integrations/create/scan-local")
        .acting_as(&alice)
        .from("/media-server-integrations/create")
        .json(json!({"type": "local", "local_media_paths": local_media_paths}))
        .await;
    response.assert_redirect();
    let ids: Vec<String> = paths.iter().map(|path| app::support::hash::md5(path)).collect();
    app.get("/media-server-integrations/create")
        .acting_as(&alice)
        .with_cookies_from(&response)
        .await
        .assert_inertia()
        .flash("toast.message", "Scan Complete")
        .flash("form_state.selected_library_ids", json!(ids));
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[laravel::test]
async fn managing_a_plex_server(app: Application) -> laravel::Result<()> {
    // `.test` hosts may resolve to private addresses
    app::support::settings::GeneralSettings::save(vec![("allow_private_addresses".into(), json!(true))]).await?;
    let _http = laravel::http::client::fake()
        .with("/livetv/dvrs/7", 200)
        .with("/livetv/dvrs", json!({"MediaContainer": {"Dvr": [{"key": "7"}]}}))
        .with("/library/sections", json!({"MediaContainer": {"Directory": []}}))
        .with("/media/subscriptions", json!({"MediaContainer": {}}))
        .with(
            "plex.test:32400/",
            json!({"MediaContainer": {"friendlyName": "Den Plex", "version": "1.40"}}),
        );
    let alice = user("alice@example.com").await?;
    let den = server(
        &alice,
        "Den",
        "plex",
        Values::new()
            .set("host", "plex.test")
            .set("port", 32400)
            .set("api_key", "token")
            .set("plex_management_enabled", true)
            .set("plex_dvr_id", "7")
            .set(
                "plex_dvr_tuners",
                json!([{"device_key": "dev-1", "playlist_uuid": "gone"}]),
            ),
    )
    .await?;

    app.get(format!("/media-server-integrations/{den}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.plex_management_enabled", true)
        .equals("form.tabs.3.name", "status")
        .equals("form.tabs.4.name", "plex")
        .equals("form.tabs.5.name", "networks")
        // Only the count: nothing serves a list of a user's networks (GHSA-hfj4-3rvv-295f)
        .equals("form.tabs.5.sections.0.fields.0.input.value", "0 networks enabled")
        .equals("form.tabs.5.sections.0.fields.0.actions.0.url", "/networks")
        .missing("form.tabs.5.sections.0.fields.1")
        .equals("actions.0.name", "plex");

    // Removing the DVR forgets it and its tuners
    app.post(format!("/media-server-integrations/{den}/plex/remove-dvr"))
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_redirect();
    assert!(
        db::table("media_server_integrations")
            .filter(col("id").eq(den) & col("plex_dvr_id").is_null())
            .exists()
            .await?
    );
    Ok(())
}

#[laravel::test]
async fn a_media_servers_movies_and_series(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let library = playlist(&alice, "Library").await?;
    let other = playlist(&alice, "Other").await?;
    let den = server(&alice, "Den", "jellyfin", Values::new().set("playlist_id", library)).await?;
    for (playlist, title) in [(library, "Heat"), (other, "Ronin")] {
        insert(
            "channels",
            Values::new()
                .set("title", title)
                .set("name", title)
                .set("url", format!("http://provider.test/{title}.mkv"))
                .set("is_vod", true)
                .set("user_id", alice.id)
                .set("playlist_id", playlist),
        )
        .await?;
    }
    series(&alice, library, Values::new()).await?;

    app.get(format!("/media-server-integrations/{den}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("table.active_tab", "movies")
        .equals("table.tabs.0.badge", 1)
        .equals("table.tabs.1.badge", 1)
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.info", "Heat");

    app.get(format!("/media-server-integrations/{den}/edit?activeTab=series"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("table.active_tab", "series")
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.name", "Show");
    Ok(())
}

#[laravel::test]
async fn an_aiostreams_servers_titles_and_rescans(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let alice = user("alice@example.com").await?;
    let library = playlist(&alice, "AIOStreams").await?;
    let aio = server(&alice, "Addon", "aiostreams", Values::new().set("playlist_id", library)).await?;
    let profile = insert(
        "aio_streams_match_profiles",
        Values::new().set("name", "4K").set("user_id", alice.id),
    )
    .await?;
    let mut movies = Vec::new();
    for (title, custom) in [("Heat", true), ("Synced", false)] {
        movies.push(
            insert(
                "channels",
                Values::new()
                    .set("title", title)
                    .set("name", title)
                    .set("url", format!("http://provider.test/{title}.mkv"))
                    .set("is_vod", true)
                    .set("is_custom", custom)
                    .set("aio_resolution_status", "resolved")
                    .set("movie_data", json!({"aiostreams": {"manual_keys": ["a"], "kept": 1}}))
                    .set("user_id", alice.id)
                    .set("playlist_id", library),
            )
            .await?,
        );
    }
    let show = series(&alice, library, Values::new().set("is_custom", true)).await?;
    let first = season(&alice, library, show, 1).await?;
    let aired = episode(&alice, library, show, first).await?;
    let upcoming = episode(&alice, library, show, first).await?;
    db::table("episodes")
        .filter(col("id").eq(aired))
        .update(Values::new().set("aio_resolution_status", "resolved"))
        .await?;
    db::table("episodes")
        .filter(col("id").eq(upcoming))
        .update(Values::new().set("aio_resolution_status", "scheduled"))
        .await?;

    app.get(format!("/media-server-integrations/{aio}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("table.tabs.0.badge", 1)
        .equals("table.tabs.1.badge", 1)
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.info", "Heat")
        .equals("table.rows.0.cells.aio_resolution_status", "Resolved")
        .equals("table.rows.0.descriptions.aio_resolution_status", "Manually selected")
        .equals("table.rows.0.actions.0", "rescan");

    app.get(format!("/media-server-integrations/{aio}/edit?activeTab=series"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("table.rows.0.cells.resolved_episodes_count", 1)
        .equals("table.rows.0.cells.scheduled_episodes_count", 1)
        .equals("table.rows.0.cells.failed_episodes_count", 0);

    app.post(format!("/media-server-integrations/aio-movies/{}/rescan", movies[0]))
        .acting_as(&alice)
        .json(json!({"profile_id": profile.to_string()}))
        .await
        .assert_redirect();
    assert_eq!(
        value::<String>("channels", movies[0], "aio_resolution_status").await?,
        "pending"
    );
    assert_eq!(
        value::<i64>("channels", movies[0], "aio_match_profile_id").await?,
        profile
    );
    assert_eq!(
        value::<serde_json::Value>("channels", movies[0], "movie_data").await?,
        json!({"aiostreams": {"kept": 1}})
    );
    queue.assert_pushed_where::<ResolveAioStreamsChannel>(|job| job.channel_id == movies[0]);

    app.post("/media-server-integrations/aio-series/rescan")
        .acting_as(&alice)
        .json(json!({"keys": [show.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(
        value::<String>("episodes", aired, "aio_resolution_status").await?,
        "pending"
    );
    assert_eq!(
        value::<String>("episodes", upcoming, "aio_resolution_status").await?,
        "scheduled"
    );
    queue.assert_pushed_where::<ResolveAioStreamsEpisode>(|job| job.episode_id == aired);
    queue.assert_not_pushed_where::<ResolveAioStreamsEpisode>(|job| job.episode_id == upcoming);
    Ok(())
}

#[laravel::test]
async fn the_create_wizard_checks_a_step_before_moving_on(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let step = |only: &str, body: serde_json::Value| {
        app.post("/media-server-integrations")
            .acting_as(&alice)
            .header("Precognition", "true")
            .header("Precognition-Validate-Only", only)
            .json(body)
    };

    // The connection step: an Emby server needs its API key, unless it signs in as a user
    let connection = "name,type,host,port,auth_method,api_key,server_username,server_password";
    step(
        connection,
        json!({"name": "Den", "type": "emby", "host": "10.0.0.2", "port": 8096, "auth_method": "api_key", "api_key": ""}),
    )
    .await
    .assert_invalid(&["api_key"])
    .assert_valid(&["selected_library_ids"]);
    step(
        connection,
        json!({"name": "Den", "type": "emby", "host": "10.0.0.2", "port": 8096, "auth_method": "user", "server_username": "alice"}),
    )
    .await
    .assert_successful_precognition();
    step(
        connection,
        json!({"name": "Den", "type": "emby", "host": "10.0.0.2", "port": 8096, "auth_method": "api_key", "api_key": "key"}),
    )
    .await
    .assert_successful_precognition();

    // The libraries step: discovered first, then at least one picked while the server imports
    let libraries = "type,enabled,import_movies,import_series,available_libraries,selected_library_ids";
    let films = json!([{"id": "7", "name": "Films", "type": "movies", "item_count": 3}]);
    step(
        libraries,
        json!({"type": "emby", "enabled": true, "import_movies": true, "import_series": false}),
    )
    .await
    .assert_invalid(&["selected_library_ids"]);
    step(
        libraries,
        json!({"type": "emby", "enabled": true, "import_movies": true, "available_libraries": films, "selected_library_ids": []}),
    )
    .await
    .assert_invalid(&["selected_library_ids"]);
    step(
        libraries,
        json!({"type": "emby", "enabled": true, "import_movies": true, "available_libraries": films, "selected_library_ids": ["7"]}),
    )
    .await
    .assert_successful_precognition();
    // Not importing needs no libraries
    step(
        libraries,
        json!({"type": "emby", "enabled": true, "import_movies": false, "import_series": false}),
    )
    .await
    .assert_successful_precognition();

    // Nothing is saved
    assert!(
        !db::table("media_server_integrations")
            .filter(col("user_id").eq(alice.id))
            .exists()
            .await?
    );
    Ok(())
}

// GHSA-p56r-j98w-p8p6
#[laravel::test]
async fn only_an_admins_local_media_reads_this_server(app: Application) -> laravel::Result<()> {
    let bob = user("bob@example.com").await?;
    let folder = std::env::temp_dir().join(format!("m3ue-media-{}", laravel::str::uuid()));
    std::fs::create_dir_all(&folder).map_err(|error| laravel::Error::msg(error.to_string()))?;
    let film = folder.join("One (2001).mkv");
    std::fs::write(&film, b"film").map_err(|error| laravel::Error::msg(error.to_string()))?;
    let paths = json!([{"name": "Films", "path": folder.to_string_lossy(), "type": "movies"}]);

    app.post("/media-server-integrations")
        .acting_as(&bob)
        .json(json!({"name": "Films", "type": "local", "enabled": true, "local_media_paths": paths}))
        .await
        .assert_forbidden();
    let response = app
        .post("/media-server-integrations/create/scan-local")
        .acting_as(&bob)
        .from("/media-server-integrations/create")
        .json(json!({"type": "local", "local_media_paths": paths}))
        .await;
    app.get("/media-server-integrations/create")
        .acting_as(&bob)
        .with_cookies_from(&response)
        .await
        .assert_inertia()
        .missing("flash.form_state");

    // One made before only admins could, by its owner's rights now
    let den = server(&bob, "Den", "local", Values::new().set("local_media_paths", paths)).await?;
    let item = app::support::hash::base64_encode(film.to_string_lossy().as_bytes())
        .replace('+', "%2B")
        .replace('/', "%2F")
        .replace('=', "%3D");
    let stream = app::support::url::signed_relative(&format!("/local-media/{den}/stream/{item}?v=1"));
    app.get(&stream).await.assert_forbidden();
    db::table("users")
        .filter(col("id").eq(bob.id))
        .update(Values::new().set("is_admin", true))
        .await?;
    app.get(&stream).await.assert_ok();
    let _ = std::fs::remove_dir_all(&folder);
    Ok(())
}
