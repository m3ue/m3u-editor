//! EPGs: the user's EPG sources (not the merged ones), with their counts and progress, and the
//! actions on them.

use app::jobs::{ProcessEpgImport, StartEpgCache};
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

async fn epg(user: &User, name: &str, values: Values) -> laravel::Result<i64> {
    db::table("epgs")
        .insert_get_id(
            values
                .set("name", name)
                .set("uuid", laravel::str::uuid())
                .set("user_id", user.id),
            "id",
        )
        .await
}

async fn channels(user: &User, epg_id: i64, count: usize) -> laravel::Result<()> {
    for index in 0..count {
        db::table("epg_channels")
            .insert(
                Values::new()
                    .set("name", format!("Channel {index}"))
                    .set("channel_id", format!("channel.{index}"))
                    .set("epg_id", epg_id)
                    .set("user_id", user.id),
            )
            .await?;
    }
    Ok(())
}

async fn column<T: laravel::db::Decode + Send + 'static>(epg_id: i64, name: &str) -> laravel::Result<T> {
    db::table("epgs")
        .filter(col("id").eq(epg_id))
        .value::<T>(name)
        .await?
        .or_abort(404)
}

#[laravel::test]
async fn users_list_their_own_epgs_with_counts(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let guide = epg(
        &alice,
        "Guide",
        Values::new()
            .set("status", "completed")
            .set("auto_sync", false)
            .set("sync_time", 3725.0),
    )
    .await?;
    epg(&alice, "Syncing", Values::new().set("status", "processing")).await?;
    epg(&alice, "Merged", Values::new().set("is_merged", true)).await?;
    epg(&bob, "Bob's", Values::new()).await?;
    channels(&alice, guide, 3).await?;

    let uuid: laravel::str::Uuid = column(guide, "uuid").await?;
    app.get("/epgs?sort=name&direction=asc")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("epgs/Index")
        .equals("table.pagination.total", 2)
        .equals("table.rows.0.cells.name", "Guide")
        .equals("table.rows.0.cells.status", "Completed")
        .equals("table.rows.0.cells.channels_count", 3)
        .equals("table.rows.0.cells.sync_interval", "N/A")
        .equals("table.rows.0.cells.sync_time", "01:02:05")
        .equals("table.rows.0.urls.download", format!("/epgs/{uuid}/epg.xml"))
        .equals("table.rows.0.selectable", true)
        .equals(
            "table.rows.0.actions",
            json!([
                "process",
                "cache",
                "download",
                "mediaflow",
                "reset",
                "delete",
                "edit",
                "view"
            ]),
        )
        .equals("table.rows.1.cells.name", "Syncing")
        .equals("table.rows.1.selectable", false)
        .equals("table.poll", 3);

    // Sorted by the channel count
    app.get("/epgs?sort=channels_count&direction=desc")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.rows.0.cells.name", "Guide");
    Ok(())
}

#[laravel::test]
async fn processing_queues_a_forced_import_of_the_users_own_epg(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessEpgImport>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let guide = epg(
        &alice,
        "Guide",
        Values::new()
            .set("status", "failed")
            .set("progress", 40.0)
            .set("resync_attempt", 2),
    )
    .await?;
    let other = epg(&bob, "Bob's", Values::new()).await?;

    app.post(format!("/epgs/{other}/process"))
        .acting_as(&alice)
        .await
        .assert_status(404);
    app.post(format!("/epgs/{guide}/process"))
        .acting_as(&alice)
        .from("/epgs")
        .await
        .assert_redirect_to("/epgs");

    assert_eq!(column::<String>(guide, "status").await?, "processing");
    assert_eq!(column::<f64>(guide, "progress").await?, 0.0);
    assert_eq!(column::<i16>(guide, "resync_attempt").await?, 0);
    queue.assert_pushed_where::<ProcessEpgImport>(|job| job.epg_id == guide && job.force);

    // A processing EPG can't be processed again
    app.post(format!("/epgs/{guide}/process"))
        .acting_as(&alice)
        .await
        .assert_forbidden();
    queue.assert_pushed_times::<ProcessEpgImport>(1);
    Ok(())
}

#[laravel::test]
async fn bulk_actions_skip_other_users_and_processing_epgs(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<StartEpgCache>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let guide = epg(&alice, "Guide", Values::new().set("status", "completed")).await?;
    let syncing = epg(&alice, "Syncing", Values::new().set("status", "processing")).await?;
    let other = epg(&bob, "Bob's", Values::new().set("status", "completed")).await?;

    app.post("/epgs/cache")
        .acting_as(&alice)
        .from("/epgs")
        .json(json!({"keys": [guide.to_string(), syncing.to_string(), other.to_string()]}))
        .await
        .assert_redirect_to("/epgs");

    queue.assert_pushed_times::<StartEpgCache>(1);
    queue.assert_pushed_where::<StartEpgCache>(|job| job.notify);
    assert_eq!(column::<String>(guide, "status").await?, "processing");
    assert_eq!(column::<String>(other, "status").await?, "completed");
    Ok(())
}

#[laravel::test]
async fn reset_switch_and_delete(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let guide = epg(
        &alice,
        "Guide",
        Values::new()
            .set("status", "failed")
            .set("errors", "boom")
            .set("auto_sync", true),
    )
    .await?;

    app.post(format!("/epgs/{guide}/reset"))
        .acting_as(&alice)
        .from("/epgs")
        .await
        .assert_redirect_to("/epgs");
    assert_eq!(column::<String>(guide, "status").await?, "pending");
    assert_eq!(
        db::table("epgs")
            .filter(col("id").eq(guide) & col("errors").is_null())
            .count()
            .await?,
        1
    );

    app.put(format!("/epgs/{guide}/flags"))
        .acting_as(&alice)
        .from("/epgs")
        .json(json!({"auto_sync": false}))
        .await
        .assert_redirect_to("/epgs");
    assert!(!column::<bool>(guide, "auto_sync").await?);

    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", alice.id),
            "id",
        )
        .await?;
    db::table("epg_maps")
        .insert(
            Values::new()
                .set("name", "Map")
                .set("uuid", laravel::str::uuid())
                .set("epg_id", guide)
                .set("playlist_id", playlist)
                .set("user_id", alice.id),
        )
        .await?;
    app.delete(format!("/epgs/{guide}"))
        .acting_as(&alice)
        .from("/epgs")
        .await
        .assert_redirect_to("/epgs");
    assert_eq!(db::table("epgs").filter(col("id").eq(guide)).count().await?, 0);
    assert_eq!(db::table("epg_maps").filter(col("epg_id").eq(guide)).count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn an_uploaded_epg_downloads_its_file(app: Application) -> laravel::Result<()> {
    let taylor = user("taylor@example.com").await?;
    let xml = "<?xml version=\"1.0\"?><tv><channel id=\"uploaded.one\"/></tv>";
    let disk = app::support::storage::local_disk();
    std::fs::create_dir_all(disk.join("epgs"))?;
    std::fs::write(disk.join("epgs/uploaded-guide.xml"), xml)?;
    // The upload is stored as the PHP app cast it: the path, JSON-encoded
    let id = epg(
        &taylor,
        "Uploaded Guide",
        Values::new().set("uploads", "\"epgs/uploaded-guide.xml\""),
    )
    .await?;
    let uuid: String = db::table("epgs")
        .filter(col("id").eq(id))
        .value::<laravel::str::Uuid>("uuid")
        .await?
        .map(|uuid| uuid.to_string())
        .unwrap_or_default();

    app.get(format!("/epgs/{uuid}/epg.xml"))
        .await
        .assert_ok()
        .assert_header("content-type", "application/xml")
        .assert_see(xml);
    std::fs::remove_file(disk.join("epgs/uploaded-guide.xml"))?;
    Ok(())
}

async fn uuid_of(id: i64) -> laravel::Result<String> {
    Ok(db::table("epgs")
        .filter(col("id").eq(id))
        .value::<laravel::str::Uuid>("uuid")
        .await?
        .map(|uuid| uuid.to_string())
        .unwrap_or_default())
}

#[laravel::test]
async fn only_an_admins_local_path_downloads(app: Application) -> laravel::Result<()> {
    let secret = std::env::temp_dir().join(format!("{}.env", laravel::str::uuid()));
    std::fs::write(&secret, "APP_KEY=base64:secret")?;
    let path = secret.display().to_string();

    // Anyone's file route needs no sign-in, so a user's path would read any file (GHSA-22w2-rjf8-2px6)
    let taylor = user("taylor@example.com").await?;
    let theirs = epg(&taylor, "Local Guide", Values::new().set("url", path.as_str())).await?;
    app.get(format!("/epgs/{}/epg.xml", uuid_of(theirs).await?))
        .await
        .assert_status(404)
        .assert_dont_see("APP_KEY");

    db::table("users")
        .filter(col("id").eq(taylor.id))
        .update(Values::new().set("is_admin", true))
        .await?;
    app.get(format!("/epgs/{}/epg.xml", uuid_of(theirs).await?))
        .await
        .assert_ok()
        .assert_see("APP_KEY=base64:secret");

    std::fs::remove_file(secret)?;
    Ok(())
}

#[laravel::test]
async fn a_generated_guide_reads_only_an_admins_local_path(app: Application) -> laravel::Result<()> {
    // Guides are cached by playlist id, which other tests' playlists share
    let _disk = laravel::storage::fake("local")?;
    let file = std::env::temp_dir().join(format!("{}.xml", laravel::str::uuid()));
    std::fs::write(
        &file,
        r#"<tv><channel id="news"><display-name>News</display-name></channel><programme channel="news" start="20260101000000 +0000" stop="20260101010000 +0000"><title>Local Bulletin</title></programme></tv>"#,
    )?;
    let taylor = user("taylor@example.com").await?;
    let guide = epg(
        &taylor,
        "Local Guide",
        Values::new().set("url", file.display().to_string()),
    )
    .await?;
    let epg_channel: i64 = db::table("epg_channels")
        .insert_get_id(
            Values::new()
                .set("name", "News")
                .set("channel_id", "news")
                .set("epg_id", guide)
                .set("user_id", taylor.id),
            "id",
        )
        .await?;

    for is_admin in [false, true] {
        db::table("users")
            .filter(col("id").eq(taylor.id))
            .update(Values::new().set("is_admin", is_admin))
            .await?;
        // A playlist each, as a generated guide is kept
        let uuid = laravel::str::uuid().to_string();
        let playlist: i64 = db::table("playlists")
            .insert_get_id(
                Values::new()
                    .set("name", "News")
                    .set("uuid", uuid.clone())
                    .set("user_id", taylor.id)
                    .set("url", "https://example.com/list.m3u")
                    .set("sync_interval", "0 0 * * *"),
                "id",
            )
            .await?;
        db::table("channels")
            .insert(
                Values::new()
                    .set("title", "News")
                    .set("name", "News")
                    .set("url", "https://example.com/news.ts")
                    .set("enabled", true)
                    .set("user_id", taylor.id)
                    .set("playlist_id", playlist)
                    .set("epg_channel_id", epg_channel),
            )
            .await?;
        let response = app.get(format!("/{uuid}/epg.xml")).await;
        response.assert_ok();
        if is_admin {
            response.assert_see("Local Bulletin");
        } else {
            response.assert_dont_see("Local Bulletin");
        }
    }
    std::fs::remove_file(file)?;
    Ok(())
}
