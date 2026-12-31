//! An Emby server's Managed Libraries: publishing a group into an existing library, the
//! Enabled switch, the edit form, Reconcile and delete.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn integrator(email: &str) -> laravel::Result<User> {
    let id = insert(
        "users",
        Values::new()
            .set("name", email)
            .set("email", email)
            .set("password", "unused")
            .set("permissions", json!(["use_integrations"]))
            .set("created_at", laravel::now())
            .set("updated_at", laravel::now()),
    )
    .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn mapping_column<T: laravel::db::Decode + Send + 'static>(id: i64, name: &str) -> laravel::Result<T> {
    db::table("emby_library_mappings")
        .filter(col("id").eq(id))
        .value::<T>(name)
        .await?
        .or_abort(404)
}

#[laravel::test]
async fn publishing_and_managing_an_emby_library(app: Application) -> laravel::Result<()> {
    let alice = integrator("alice@example.com").await?;
    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid())
            .set("user_id", alice.id),
    )
    .await?;
    let action = insert(
        "groups",
        Values::new()
            .set("name", "Action")
            .set("type", "vod")
            .set("user_id", alice.id)
            .set("playlist_id", playlist),
    )
    .await?;
    let emby = insert(
        "media_server_integrations",
        Values::new()
            .set("name", "Den")
            .set("type", "emby")
            .set("host", "emby")
            .set("port", 8096)
            .set("api_key", "key")
            .set("playlist_id", playlist)
            .set("user_id", alice.id)
            .set("emby_publisher_writable_paths", json!(["/media/strm"]))
            .set(
                "available_libraries",
                json!([
                    {"id": "lib1", "name": "Movies", "type": "movies", "paths": ["/media/strm/movies"]},
                    {"id": "music", "name": "Music", "type": "music", "paths": ["/media/music"]},
                ]),
            ),
    )
    .await?;
    let http = laravel::http::client::fake()
        .with(
            "/M3uEditor/Managed/Setup/V1",
            json!({"Ready": true, "CapabilityVersion": 1, "IntegrationId": emby, "ConfirmedRoot": "/media/strm"}),
        )
        .with(
            "/Library/VirtualFolders",
            json!([{"ItemId": "lib1", "Name": "Movies", "CollectionType": "movies", "Locations": ["/media/strm/movies"]}]),
        );

    app.get(format!("/media-server-integrations/{emby}/edit?activeTab=libraries"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("table.active_tab", "libraries")
        .equals("table.tabs.2.name", "libraries")
        .equals("table.tabs.2.badge", 0)
        .equals("table.header_actions.1.name", "publish");

    app.post(format!("/media-server-integrations/{emby}/emby-libraries"))
        .acting_as(&alice)
        .json(json!({
            "publication_type": "movies",
            "publish_all": false,
            "sources": [format!("vod:{action}")],
            "destination": "lib1",
        }))
        .await
        .assert_redirect();
    let mapping: i64 = db::table("emby_library_mappings")
        .filter(col("media_server_integration_id").eq(emby))
        .value("id")
        .await?
        .or_abort(404)?;
    assert_eq!(mapping_column::<String>(mapping, "status").await?, "planned");
    assert_eq!(mapping_column::<String>(mapping, "source_label").await?, "Action");
    assert_eq!(mapping_column::<String>(mapping, "target_library_id").await?, "lib1");
    assert!(!mapping_column::<bool>(mapping, "is_managed").await?);
    assert!(
        mapping_column::<String>(mapping, "output_path")
            .await?
            .starts_with("/media/strm/movies/action-")
    );
    assert_eq!(
        mapping_column::<String>(mapping, "last_planned_revision").await?.len(),
        64
    );
    // The companion was bound to this integration
    assert_eq!(
        db::table("media_server_integrations")
            .filter(col("id").eq(emby))
            .value::<String>("emby_managed_setup_root")
            .await?
            .as_deref(),
        Some("/media/strm")
    );

    // Publishing it again is refused
    app.post(format!("/media-server-integrations/{emby}/emby-libraries"))
        .acting_as(&alice)
        .json(json!({
            "publication_type": "movies",
            "sources": [format!("vod:{action}")],
            "destination": "lib1",
        }))
        .await
        .assert_invalid(&["sources"]);

    app.get(format!("/media-server-integrations/{emby}/edit?activeTab=libraries"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.source_label", "Action")
        .equals("table.rows.0.cells.status", "planned")
        .equals("table.rows.0.values.destination_mode", "existing");

    app.post(format!(
        "/media-server-integrations/{emby}/emby-libraries/{mapping}/flags"
    ))
    .acting_as(&alice)
    .json(json!({"enabled": false}))
    .await
    .assert_redirect();
    assert!(!mapping_column::<bool>(mapping, "enabled").await?);

    app.put(format!("/media-server-integrations/{emby}/emby-libraries/{mapping}"))
        .acting_as(&alice)
        .json(json!({
            "enabled": true,
            "destination_mode": "existing",
            "target_library_id": "lib1",
            "output_path": "/media/strm/movies",
            "source_kind": "vod_group",
            "source_identifier": [action.to_string()],
            "naming": "title",
            "cleanup": "keep",
            "nfo": false,
            "versions": true,
            "refresh": true,
        }))
        .await
        .assert_redirect();
    assert_eq!(
        mapping_column::<String>(mapping, "output_path").await?,
        "/media/strm/movies"
    );
    let options: Value = mapping_column(mapping, "options").await?;
    assert_eq!(options["naming"], "title");
    assert_eq!(options["cleanup"], "keep");
    assert_eq!(options["nfo"], false);

    db::table("emby_library_mappings")
        .filter(col("id").eq(mapping))
        .update(Values::new().set("status", "failed"))
        .await?;
    app.post(format!(
        "/media-server-integrations/{emby}/emby-libraries/{mapping}/reconcile"
    ))
    .acting_as(&alice)
    .json(json!({}))
    .await
    .assert_redirect();
    assert_eq!(mapping_column::<String>(mapping, "status").await?, "planned");
    assert!(
        http.sent()
            .iter()
            .any(|request| request.url().ends_with("/Library/VirtualFolders"))
    );

    app.post(format!("/media-server-integrations/{emby}/emby-libraries/delete"))
        .acting_as(&alice)
        .json(json!({"keys": [mapping.to_string()]}))
        .await
        .assert_redirect();
    assert!(
        !db::table("emby_library_mappings")
            .filter(col("id").eq(mapping))
            .exists()
            .await?
    );
    Ok(())
}

#[laravel::test]
async fn the_managed_libraries_need_an_admin_key(app: Application) -> laravel::Result<()> {
    let alice = integrator("alice@example.com").await?;
    let emby = insert(
        "media_server_integrations",
        Values::new()
            .set("name", "Den")
            .set("type", "emby")
            .set("auth_method", "user")
            .set("user_id", alice.id),
    )
    .await?;
    app.get(format!("/media-server-integrations/{emby}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .missing("table.tabs.2");
    app.post(format!("/media-server-integrations/{emby}/emby-libraries"))
        .acting_as(&alice)
        .json(json!({"publication_type": "movies", "publish_all": true, "destination": "lib1"}))
        .await
        .assert_forbidden();
    Ok(())
}

/// The companion reports for the libraries of its login's owner, and only through a login the
/// owner lets publish.
#[laravel::test]
async fn only_a_publishing_login_reports_a_sync(app: Application) -> laravel::Result<()> {
    let queue = laravel::queue::fake();
    let mut published = Vec::new();
    for name in ["alice", "bob"] {
        let owner = integrator(&format!("{name}@example.com")).await?;
        let playlist = insert(
            "playlists",
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid())
                .set("user_id", owner.id),
        )
        .await?;
        for (login, publishes) in [("companion", true), ("viewer", false)] {
            let auth = insert(
                "playlist_auths",
                Values::new()
                    .set("name", login)
                    .set("username", format!("{name}-{login}"))
                    .set("password", "secret")
                    .set("library_publishing_enabled", publishes)
                    .set("user_id", owner.id),
            )
            .await?;
            insert(
                "authenticatables",
                Values::new()
                    .set("playlist_auth_id", auth)
                    .set("authenticatable_type", "playlist")
                    .set("authenticatable_id", playlist),
            )
            .await?;
        }
        insert(
            "playlist_aliases",
            Values::new()
                .set("name", "Alias")
                .set("uuid", laravel::str::uuid())
                .set("playlist_id", playlist)
                .set("username", format!("{name}-alias"))
                .set("password", "secret")
                .set("user_id", owner.id),
        )
        .await?;
        let emby = insert(
            "media_server_integrations",
            Values::new()
                .set("name", "Den")
                .set("type", "emby")
                .set("host", "emby")
                .set("api_key", "key")
                .set("user_id", owner.id),
        )
        .await?;
        let library = laravel::str::uuid().to_string();
        let mapping = insert(
            "emby_library_mappings",
            Values::new()
                .set("uuid", library.as_str())
                .set("media_server_integration_id", emby)
                .set("source_kind", "vod")
                .set("source_identifier", "all")
                .set("source_label", "Movies")
                .set("target_library_name", "Movies")
                .set("collection_type", "movies")
                .set("output_path", "/media/strm")
                .set("options", json!({}))
                .set("last_planned_revision", "a".repeat(64))
                .set("user_id", owner.id),
        )
        .await?;
        published.push((emby, library, mapping));
    }
    let [(emby, library, mapping), (bobs_emby, bobs_library, bobs_mapping)] = &published[..] else {
        unreachable!("two owners");
    };
    let report = async |login: &str, emby: &i64, library: &str, revision: &str, status: &str| {
        let response = app
            .post("/player_api.php")
            .json(json!({
                "username": login,
                "password": "secret",
                "action": "m3u_editor_sync_result",
                "api_version": 1,
                "integration_id": emby,
                "mapping_uuid": library,
                "revision": revision,
                "status": status,
                "error": "POST https://user:hidden@provider.test token=hidden",
            }))
            .await;
        let answer = response.json();
        (
            response.status().as_u16(),
            answer["error"]["code"].as_str().unwrap_or_default().to_owned(),
        )
    };
    let current = "a".repeat(64);

    for login in ["alice-viewer", "alice-alias"] {
        let refused = report(login, emby, library, &current, "success").await;
        assert_eq!(refused, (403, "library_publishing_unavailable".to_owned()), "{login}");
    }
    for (emby, library) in [(bobs_emby, bobs_library), (emby, bobs_library), (bobs_emby, library)] {
        let refused = report("alice-companion", emby, library, &current, "success").await;
        assert_eq!(refused, (404, "mapping_not_found".to_owned()));
    }
    let stale = report("alice-companion", emby, library, &"b".repeat(64), "success").await;
    assert_eq!(stale, (409, "stale_revision".to_owned()));
    for id in [mapping, bobs_mapping] {
        assert_eq!(mapping_column::<String>(*id, "status").await?, "idle");
    }
    queue.assert_nothing_pushed();

    let failed = report("alice-companion", emby, library, &current, "failed").await;
    assert_eq!(failed, (422, "sync_failed".to_owned()));
    let error = mapping_column::<String>(*mapping, "error_summary").await?;
    assert!(!error.contains("hidden") && !error.contains("provider.test"), "{error}");

    // The second report of a revision refreshes nothing more
    for _ in 0..2 {
        let applied = report("alice-companion", emby, library, &current, "success").await;
        assert_eq!(applied, (200, String::new()));
    }
    assert_eq!(mapping_column::<String>(*mapping, "status").await?, "synced");
    queue.assert_pushed_times::<app::jobs::RefreshMediaServerLibrary>(1);
    Ok(())
}
