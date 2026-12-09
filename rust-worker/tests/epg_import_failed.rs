//! `ProcessEpgImport::failImport()` for a failed channel import: the EPG marked failed, the
//! owner notified and, while the EPG has retries left, a resync scheduled; the job's own
//! failure drops the download that never became the guide file.

use std::path::PathBuf;

use app::epg::import::fail_import;
use app::jobs::{ImportEpgChannels, RequestEditorJob};
use laravel::db::{self, Values};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel::time::tz::TimeZone;
use laravel::{broadcast, queue, storage};

async fn epg(auto_resync: bool, attempt: i16) -> laravel::Result<(i64, i64)> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    let epg_id: i64 = db::table("epgs")
        .insert_get_id(
            Values::new()
                .set("name", "Guide")
                .set("uuid", laravel::str::uuid())
                .set("user_id", user_id)
                .set("status", "processing")
                .set("processing", true)
                .set("processing_phase", "import")
                .set("progress", 40)
                .set("auto_resync_on_failure", auto_resync)
                .set("auto_resync_retries", 3)
                .set("resync_attempt", attempt),
            "id",
        )
        .await?;
    Ok((user_id, epg_id))
}

#[laravel::test]
async fn fails_the_import_and_schedules_a_resync(app: Application) -> laravel::Result<()> {
    let broadcasts = broadcast::fake();
    let queue = queue::fake();
    let (user_id, epg_id) = epg(true, 1).await?;

    fail_import(epg_id, "The EPG file is not valid XMLTV.", &TimeZone::UTC).await?;

    app.assert_database_has(
        "epgs",
        json!({
            "id": epg_id,
            "status": "failed",
            "errors": "The EPG file is not valid XMLTV.",
            "progress": 100,
            "processing": false,
            "processing_phase": null,
            "resync_attempt": 2,
        }),
    )
    .await;
    let bell: Vec<(String,)> = db::table("notifications")
        .select([db::raw!("data::json->>'title'").alias("title")])
        .filter(db::col("notifiable_id").eq(user_id))
        .order_by("created_at")
        .get()
        .await?;
    let mut titles: Vec<String> = bell.into_iter().map(|(title,)| title).collect();
    titles.sort();
    assert_eq!(titles, ["EPG resync queued", "Error processing \"Guide\""]);
    let sent = broadcasts.broadcast_named("Illuminate\\Notifications\\Events\\BroadcastNotificationCreated");
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].payload["body"],
        json!("Please view your notifications for details.")
    );
    queue.assert_pushed_where::<RequestEditorJob>(|job| {
        job.job == "process_epg_import" && job.data["epg_id"] == json!(epg_id) && job.delay() == 2.minutes()
    });

    Ok(())
}

#[laravel::test]
async fn stops_resyncing_once_the_retries_are_spent(app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let queue = queue::fake();
    let (_, epg_id) = epg(true, 3).await?;

    fail_import(epg_id, "No channels found.", &TimeZone::UTC).await?;

    app.assert_database_has("epgs", json!({ "id": epg_id, "status": "failed", "resync_attempt": 3 }))
        .await;
    queue.assert_not_pushed::<RequestEditorJob>();

    Ok(())
}

#[laravel::test]
async fn drops_the_download_and_keeps_the_guide_and_channels(app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _queue = queue::fake();
    let local = storage::fake("local")?;
    let (user_id, epg_id) = epg(false, 0).await?;
    let channel_id: i64 = db::table("epg_channels")
        .insert_get_id(
            Values::new()
                .set("name", "One")
                .set("channel_id", "one")
                .set("epg_id", epg_id)
                .set("user_id", user_id),
            "id",
        )
        .await?;
    local.put("epg/guide.xml", "last good guide").await?;
    local.put("epg/guide.xml.download", "truncated").await?;
    let error = "The EPG file ended early or is malformed (unexpected end of file). The existing EPG data was kept.";

    ImportEpgChannels {
        epg_id,
        file: PathBuf::from("epg/guide.xml.download"),
        timezone: Some("UTC".into()),
        context: json!({ "download_path": "epg/guide.xml.download", "queued_at": 0.0 }),
    }
    .fail(error)
    .await?;

    app.assert_database_has(
        "epgs",
        json!({ "id": epg_id, "status": "failed", "processing": false, "errors": error }),
    )
    .await;
    app.assert_database_has("epg_channels", json!({ "id": channel_id }))
        .await;
    local.assert_exists("epg/guide.xml").await;
    local.assert_missing("epg/guide.xml.download").await;

    Ok(())
}
