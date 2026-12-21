//! Assets: the cached logos, uploads and placeholders, indexed as the page opens, with their
//! preview, upload, rescan and deletes.

use app::models::{Asset, User};
use laravel::db::{self, Values, col};
use laravel::storage;
use laravel::testing::prelude::*;
use serde_json::json;

const PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 31, 21, 196,
    137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 218, 99, 100, 96, 248, 95, 15, 0, 2, 135, 1, 128, 235, 71, 186, 146, 0, 0,
    0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

async fn user(email: &str, is_admin: bool, permissions: serde_json::Value) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", is_admin)
                .set("permissions", permissions)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn asset(path: &str) -> laravel::Result<Option<Asset>> {
    Asset::query().filter(Asset::path.eq(path)).first().await
}

#[laravel::test]
async fn the_page_indexes_the_files_and_shows_their_stats(app: Application) -> laravel::Result<()> {
    let local = storage::fake("local")?;
    let public = storage::fake("public")?;
    local.put("cached-logos/logo_a.png", PNG).await?;
    local.put("cached-logos/logo_a@w100.png", PNG).await?;
    local
        .put(
            "cached-logos/logo_a.meta.json",
            r#"{"source_url":"https://example.com/a.png"}"#,
        )
        .await?;
    public.put("assets/library/poster.png", PNG).await?;
    public.put("placeholder.png", PNG).await?;
    // A row whose file is gone is pruned
    db::table("assets")
        .insert(
            Values::new()
                .set("disk", "public")
                .set("path", "assets/library/gone.png")
                .set("source", "upload")
                .set("name", "gone.png")
                .set("is_image", true),
        )
        .await?;
    let admin = user("admin@example.com", true, json!([])).await?;
    let member = user("member@example.com", false, json!([])).await?;

    app.get("/assets").acting_as(&member).await.assert_forbidden();
    let page = app.get("/assets").acting_as(&admin).await.assert_ok().assert_inertia();
    page.component("assets/Index")
        .equals("table.pagination.total", 4)
        .equals("stats.0.value", "4")
        .equals("stats.0.description", "4 images")
        .equals("stats.2.value", "1")
        .equals("stats.3.value", "2");
    assert!(asset("assets/library/gone.png").await?.is_none());
    let logo = asset("cached-logos/logo_a.png").await?.or_abort(404)?;
    assert_eq!(
        (
            logo.source.as_str(),
            logo.disk.as_str(),
            logo.mime_type.as_deref(),
            logo.is_image
        ),
        ("logo_cache", "local", Some("image/png"), true)
    );
    assert_eq!(logo.size_bytes, Some(PNG.len() as i64));

    // The preview shows a cached logo's metadata
    let key = logo.id.to_string();
    let rows = page.prop("table.rows").cloned().unwrap_or_default();
    let row = rows
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["key"] == key.as_str()))
        .cloned()
        .unwrap_or_default();
    let fields = &row["overrides"]["preview"]["fields"];
    let metadata = fields
        .as_array()
        .and_then(|fields| fields.iter().find(|field| field["name"] == "metadata"))
        .cloned()
        .unwrap_or_default();
    assert!(metadata.to_string().contains("https://example.com/a.png"), "{metadata}");

    // Filtered to the uploads
    app.get("/assets?source=upload")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.cells.name", "poster.png");

    let preview = app.get(format!("/assets/{}/preview", logo.id)).acting_as(&admin).await;
    preview.assert_ok().assert_header("Content-Type", "image/png");
    app.get(format!("/assets/{}/preview", logo.id))
        .acting_as(&member)
        .await
        .assert_forbidden();
    Ok(())
}

#[laravel::test]
async fn uploads_are_stored_under_their_names(app: Application) -> laravel::Result<()> {
    let public = storage::fake("public")?;
    let _local = storage::fake("local")?;
    let tools = user("tools@example.com", false, json!(["use_tools"])).await?;

    app.post("/assets")
        .acting_as(&tools)
        .attach(
            "file",
            laravel::http::client::Attachment::from_data(b"not an image".to_vec(), "fake.png"),
        )
        .await
        .assert_invalid(&["file"]);
    app.post("/assets")
        .acting_as(&tools)
        .from("/assets")
        .attach(
            "file",
            laravel::http::client::Attachment::from_data(PNG.to_vec(), "channel logo.png"),
        )
        .await
        .assert_redirect_to("/assets");
    assert!(public.exists("assets/library/channel logo.png").await?);
    let uploaded = asset("assets/library/channel logo.png").await?.or_abort(404)?;
    assert_eq!((uploaded.source.as_str(), uploaded.is_image), ("upload", true));
    Ok(())
}

#[laravel::test]
async fn deleting_a_cached_logo_takes_its_metadata(app: Application) -> laravel::Result<()> {
    let local = storage::fake("local")?;
    let _public = storage::fake("public")?;
    local.put("cached-logos/logo_a.png", PNG).await?;
    local.put("cached-logos/logo_a@w100.png", PNG).await?;
    local.put("cached-logos/logo_a.meta.json", "{}").await?;
    local.put("cached-logos/logo_b.png", PNG).await?;
    let admin = user("admin@example.com", true, json!([])).await?;
    app.post("/assets/rescan")
        .acting_as(&admin)
        .from("/assets")
        .await
        .assert_redirect_to("/assets");

    // A size variant leaves the metadata its source still uses
    let variant = asset("cached-logos/logo_a@w100.png").await?.or_abort(404)?;
    app.delete(format!("/assets/{}", variant.id))
        .acting_as(&admin)
        .from("/assets")
        .await
        .assert_redirect_to("/assets");
    assert!(!local.exists("cached-logos/logo_a@w100.png").await?);
    assert!(local.exists("cached-logos/logo_a.meta.json").await?);

    let source = asset("cached-logos/logo_a.png").await?.or_abort(404)?;
    app.delete("/assets")
        .acting_as(&admin)
        .from("/assets")
        .json(json!({"keys": [source.id.to_string()]}))
        .await
        .assert_redirect_to("/assets");
    assert!(!local.exists("cached-logos/logo_a.png").await?);
    assert!(!local.exists("cached-logos/logo_a.meta.json").await?);
    assert!(asset("cached-logos/logo_a.png").await?.is_none());

    app.delete("/assets/logo-cache")
        .acting_as(&admin)
        .from("/assets")
        .await
        .assert_redirect_to("/assets");
    assert!(!local.exists("cached-logos/logo_b.png").await?);
    let remaining = Asset::query().filter(Asset::source.eq("logo_cache")).count().await?;
    assert_eq!(remaining, 0);
    Ok(())
}

#[laravel::test]
async fn a_media_url_field_uploads_into_the_library_and_picks_from_it(app: Application) -> laravel::Result<()> {
    let public = storage::fake("public")?;
    let _local = storage::fake("local")?;
    // Any signed-in user, as the old panel's picker was, not only those who may open Assets
    let alice = user("alice@example.com", false, json!([])).await?;

    app.post("/asset-picker")
        .acting_as(&alice)
        .header("Accept", "application/json")
        .attach(
            "logo_file",
            laravel::http::client::Attachment::from_data(b"not an image".to_vec(), "fake.png"),
        )
        .await
        .assert_invalid(&["logo_file"]);
    let uploaded = app
        .post("/asset-picker")
        .acting_as(&alice)
        .header("Accept", "application/json")
        .attach(
            "logo_file",
            laravel::http::client::Attachment::from_data(PNG.to_vec(), "Channel Logo.png"),
        )
        .await;
    uploaded.assert_ok();
    // Stored under a name of its own in the library, indexed, and answered with its public URL
    let url = uploaded.json()["url"].as_str().unwrap_or_default().to_owned();
    let path = url.split("/storage/").nth(1).unwrap_or_default().to_owned();
    assert!(path.starts_with("assets/library/") && path.ends_with(".png"), "{url}");
    assert!(public.exists(&path).await?);
    let indexed = asset(&path).await?.or_abort(404)?;
    assert_eq!((indexed.source.as_str(), indexed.is_image), ("upload", true));

    // Browse Library: the public disk's images, by name, those whose name has the search
    let row = |disk: &str, path: &str, name: &str, is_image: bool| {
        Values::new()
            .set("disk", disk)
            .set("path", path)
            .set("source", "upload")
            .set("name", name)
            .set("is_image", is_image)
    };
    db::table("assets")
        .insert(vec![
            row("public", "assets/library/a.png", "Alpha.png", true),
            row("public", "assets/library/notes.txt", "Alpha notes.txt", false),
            row("local", "logo-cache/b.png", "Alpha cached.png", true),
        ])
        .await?;
    // The upload's name is its own random one, so the two are checked whatever their order
    app.get("/asset-picker")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_count(2)
        .assert_json_fragment(json!({
            "name": "Alpha.png",
            "url": url.replace(&path, "assets/library/a.png"),
            // On the page's own host, whatever `APP_URL` says
            "thumbnail": "/storage/assets/library/a.png",
        }))
        .assert_json_fragment(json!({"url": url}));
    app.get("/asset-picker?search=alpha")
        .acting_as(&alice)
        .await
        .assert_json_count(1)
        .assert_json_path("0.name", "Alpha.png");
    Ok(())
}
