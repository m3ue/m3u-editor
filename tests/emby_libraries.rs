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
