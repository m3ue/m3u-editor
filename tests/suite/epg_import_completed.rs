//! The end of an EPG channel import (the editor's `EpgChannelsImported` and
//! `ProcessEpgImportComplete`): the download installed as the guide file, the owner told, the
//! EPG marked as synced with its recurring maps rerun and its cache rebuilt, or a resync while
//! the guide came back empty. A reset since queueing drops it all.

use std::path::PathBuf;

use app::epg::import;
use app::jobs::{ImportEpgChannels, ProcessEpgImport, StartEpgCache, StartEpgMap};
use app::playlist::sync_reset;
use app::support::plugin_hooks;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel::time::tz::TimeZone;
use laravel::{broadcast, queue, storage};

struct Fixture {
    user_id: i64,
    epg_id: i64,
    uuid: String,
}

async fn fixture(attributes: Values) -> laravel::Result<Fixture> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", laravel::str::uuid().to_string() + "@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    let uuid = laravel::str::uuid();
    let epg_id: i64 = db::table("epgs")
        .insert_get_id(
            attributes
                .set("name", "Guide")
                .set("uuid", uuid)
                .set("user_id", user_id)
                .set("status", "processing")
                .set("processing", true)
                .set("progress", 10)
                .set("errors", "Last time")
                .set("resync_attempt", 2),
            "id",
        )
        .await?;
    Ok(Fixture {
        user_id,
        epg_id,
        uuid: uuid.to_string(),
    })
}

async fn channel(fixture: &Fixture, batch: &str) -> laravel::Result<()> {
    db::table("epg_channels")
        .insert(
            Values::new()
                .set("name", "Old")
                .set("channel_id", "old")
                .set("source_id", format!("old-{}", fixture.epg_id))
                .set("import_batch_no", batch)
                .set("epg_id", fixture.epg_id)
                .set("user_id", fixture.user_id),
        )
        .await?;
    Ok(())
}

fn guide() -> laravel::Result<PathBuf> {
    let path = std::env::temp_dir().join(format!("{}.xml", laravel::str::uuid()));
    std::fs::write(
        &path,
        r#"<tv><channel id="news"><display-name>News</display-name></channel></tv>"#,
    )?;
    Ok(path)
}

fn importing(fixture: &Fixture, file: PathBuf, download: &str, queued_at: f64) -> ImportEpgChannels {
    ImportEpgChannels {
        epg_id: fixture.epg_id,
        file,
        timezone: Some("UTC".into()),
        context: json!({ "download_path": download, "queued_at": queued_at, "started_at": 1.0 }),
    }
}

async fn titles(fixture: &Fixture) -> laravel::Result<Vec<String>> {
    db::table("notifications")
        .select([db::raw!("data::json->>'title'").alias("title")])
        .filter(col("notifiable_id").eq(fixture.user_id))
        .pluck("title")
        .await
}

#[laravel::test]
async fn completes_the_import_and_installs_the_download(app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _hooks = plugin_hooks::fake().await?;
    let queue = queue::fake().except::<ImportEpgChannels>();
    let local = storage::fake("local")?;
    let fixture = fixture(Values::new()).await?;
    channel(&fixture, "old-batch").await?;
    let map_id: i64 = db::table("epg_maps")
        .insert_get_id(
            Values::new()
                .set("name", "Map")
                .set("uuid", laravel::str::uuid())
                .set("epg_id", fixture.epg_id)
                .set("user_id", fixture.user_id)
                .set("recurring", true),
            "id",
        )
        .await?;
    let download = format!("epg/{}/epg.xml.download", fixture.uuid);
    local.put(&download, "new guide").await?;
    let file = guide()?;

    importing(&fixture, file.clone(), &download, 0.0)
        .dispatch_sync()
        .await?;

    let channels: Vec<String> = db::table("epg_channels")
        .filter(col("epg_id").eq(fixture.epg_id))
        .pluck("channel_id")
        .await?;
    assert_eq!(channels, ["news"]);
    app.assert_database_has(
        "epgs",
        json!({ "id": fixture.epg_id, "errors": null, "progress": 100, "processing": false, "resync_attempt": 0 }),
    )
    .await;
    let synced: Option<String> = db::table("epgs")
        .filter(col("id").eq(fixture.epg_id))
        .value(db::raw!("synced::text"))
        .await?;
    assert!(synced.is_some());
    local
        .assert_contents(&format!("epg/{}/epg.xml", fixture.uuid), "new guide")
        .await;
    local.assert_missing(&download).await;
    assert_eq!(titles(&fixture).await?, ["EPG Synced"]);
    queue.assert_pushed_where::<StartEpgMap>(|map| map.epg_map_id == map_id);
    queue.assert_pushed_where::<StartEpgCache>(|cache| cache.uuid == fixture.uuid);

    std::fs::remove_file(file)?;
    Ok(())
}

#[laravel::test]
async fn retries_a_guide_that_came_back_empty(app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let queue = queue::fake();
    let fixture = fixture(
        Values::new()
            .set("channel_count", 0)
            .set("auto_resync_on_failure", true)
            .set("auto_resync_retries", 3)
            .set("resync_attempt", 0),
    )
    .await?;
    // `fixture()` sets the attempt it starts at
    db::table("epgs")
        .filter(col("id").eq(fixture.epg_id))
        .update(Values::new().set("resync_attempt", 0))
        .await?;

    import::complete(fixture.epg_id, "batch", 1.0, &TimeZone::UTC).await?;

    app.assert_database_has(
        "epgs",
        json!({
            "id": fixture.epg_id,
            "status": "pending",
            "progress": 0,
            "processing": false,
            "errors": "Channel count is 0 after sync, retrying...",
            "resync_attempt": 1,
            "synced": null,
        }),
    )
    .await;
    let mut titles = titles(&fixture).await?;
    titles.sort();
    assert_eq!(titles, ["EPG Synced", "EPG resync queued"]);
    queue.assert_pushed_where::<ProcessEpgImport>(|job| {
        job.epg_id == fixture.epg_id && job.force && job.delay() == 1.minutes()
    });
    queue.assert_not_pushed::<StartEpgCache>();
    Ok(())
}

#[laravel::test]
async fn drops_the_completion_after_a_reset(app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let queue = queue::fake().except::<ImportEpgChannels>();
    let local = storage::fake("local")?;
    let fixture = fixture(Values::new()).await?;
    let download = format!("epg/{}/epg.xml.download", fixture.uuid);
    local.put(&download, "new guide").await?;
    let queued_at = laravel::time::Timestamp::now().as_second() as f64 - 5.0;
    channel(&fixture, "previous").await?;
    sync_reset::record_reset("Epg", fixture.epg_id).await?;
    let file = guide()?;

    importing(&fixture, file.clone(), &download, queued_at)
        .dispatch_sync()
        .await?;

    app.assert_database_has(
        "epgs",
        json!({ "id": fixture.epg_id, "synced": null, "processing": true }),
    )
    .await;
    local.assert_missing(&download).await;
    local.assert_missing(&format!("epg/{}/epg.xml", fixture.uuid)).await;
    assert!(titles(&fixture).await?.is_empty());
    queue.assert_not_pushed::<StartEpgCache>();
    // Its channels stay, and so do the mappings to them
    let channels: Vec<String> = db::table("epg_channels")
        .filter(col("epg_id").eq(fixture.epg_id))
        .pluck("name")
        .await?;
    assert_eq!(channels, ["Old"]);

    std::fs::remove_file(file)?;
    Ok(())
}

#[laravel::test]
async fn refuses_a_first_guide_that_isnt_xmltv(_app: Application) -> laravel::Result<()> {
    let fixture = fixture(Values::new()).await?;
    let file = |body: &str| -> laravel::Result<PathBuf> {
        let path = std::env::temp_dir().join(format!("{}.xml", laravel::str::uuid()));
        std::fs::write(&path, body)?;
        Ok(path)
    };

    // A 200 with a body that isn't XMLTV fails even with no channels to keep (#1908)
    let not_xmltv = file("not XMLTV")?;
    let error = import::import(fixture.epg_id, Some(not_xmltv.clone()), None, &TimeZone::UTC)
        .await
        .expect_err("not XMLTV");
    assert!(error.to_string().contains("isn't valid XMLTV"), "{error}");
    assert!(!error.to_string().contains("existing EPG data was kept"), "{error}");
    std::fs::remove_file(not_xmltv)?;

    // A well-formed guide without channels still imports
    let empty = file(r#"<?xml version="1.0"?><tv generator-info-name="empty"></tv>"#)?;
    let imported = import::import(fixture.epg_id, Some(empty.clone()), None, &TimeZone::UTC).await?;
    assert_eq!(imported.map(|imported| imported.channels), Some(0));
    std::fs::remove_file(empty)?;
    Ok(())
}
