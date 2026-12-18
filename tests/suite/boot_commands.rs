//! What the container relies on at boot: `app:reset-sync-process` (the syncs a restart left
//! stuck), `app:cleanup-stale-files` (the files of deleted playlists and EPGs, and the playlist
//! guides another version cached), and the health
//! check its HEALTHCHECK probes.

use app::jobs::ProcessEpgImport;
use app::support::storage;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::Value;

async fn user() -> laravel::Result<i64> {
    db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", format!("{}@example.com", laravel::str::uuid()))
                .set("password", "x"),
            "id",
        )
        .await
}

async fn epg(user_id: i64, name: &str, auto_sync: bool) -> laravel::Result<i64> {
    db::table("epgs")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user_id)
                .set("status", "processing")
                .set("auto_sync", auto_sync),
            "id",
        )
        .await
}

#[laravel::test]
async fn resets_the_syncs_a_restart_left_stuck(app: Application) -> laravel::Result<()> {
    let queue = laravel::queue::fake();
    let user_id = user().await?;
    let playlist_id = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Stuck")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user_id)
                .set("status", "processing")
                .set("auto_sync", false)
                .set("progress", 40)
                .set("processing", json!({"live_processing": true, "other": 1})),
            "id",
        )
        .await?;
    let manual_epg = epg(user_id, "Manual", false).await?;
    let synced_epg = epg(user_id, "Synced", true).await?;

    app.command("app:reset-sync-process").await.assert_successful();

    let (status, progress, processing) = db::table("playlists")
        .select(["status", "progress", "processing"])
        .filter(col("id").eq(playlist_id))
        .first::<(String, f64, Value)>()
        .await?
        .expect("the playlist");
    assert_eq!(status, "pending");
    assert_eq!(progress, 0.0);
    assert_eq!(
        processing,
        json!({"live_processing": false, "vod_processing": false, "series_processing": false, "other": 1})
    );

    let (status, errors) = db::table("epgs")
        .select(["status", "errors"])
        .filter(col("id").eq(manual_epg))
        .first::<(String, Option<String>)>()
        .await?
        .expect("the EPG");
    assert_eq!(status, "failed");
    assert_eq!(
        errors.as_deref(),
        Some("Import appeared to hang and was reset. Please try syncing again.")
    );

    // An EPG that syncs itself is imported again
    let imports = queue.pushed::<ProcessEpgImport>();
    assert_eq!(imports.len(), 1);
    assert_eq!(imports[0].job().epg_id, synced_epg);

    let titles: Vec<String> = db::table("notifications")
        .filter(col("notifiable_id").eq(user_id))
        .pluck("data->title")
        .await?;
    assert_eq!(titles.len(), 3);
    assert!(titles.contains(&"Playlist Sync Reset: \"Stuck\"".to_owned()));
    Ok(())
}

#[laravel::test]
async fn finds_the_files_of_deleted_playlists_and_epgs(app: Application) -> laravel::Result<()> {
    let user_id = user().await?;
    let kept = laravel::str::uuid().to_string();
    db::table("epgs")
        .insert(
            Values::new()
                .set("name", "Kept")
                .set("uuid", kept.clone())
                .set("user_id", user_id)
                .set("uploads", json!(["epg/upload-kept.xml"]).to_string()),
        )
        .await?;
    let stale = laravel::str::uuid().to_string();
    let base = storage::local_disk().join("epg");
    std::fs::create_dir_all(base.join(&kept))?;
    std::fs::create_dir_all(base.join(&stale))?;
    std::fs::write(base.join("upload-kept.xml"), "")?;

    // A dry run only lists them: the disk is shared with the tests running beside this one
    let result = app.command("app:cleanup-stale-files --dry-run").await;
    result.assert_successful();
    result.assert_output_contains(&format!("Removing directory: {}", base.join(&stale).display()));
    result.assert_output_missing(&format!("Removing directory: {}", base.join(&kept).display()));
    result.assert_output_missing("upload-kept.xml");
    assert!(base.join(&stale).exists());

    std::fs::remove_dir_all(base.join(&kept))?;
    std::fs::remove_dir_all(base.join(&stale))?;
    std::fs::remove_file(base.join("upload-kept.xml"))?;
    Ok(())
}

#[laravel::test]
async fn finds_the_guides_another_version_cached(app: Application) -> laravel::Result<()> {
    let base = storage::local_disk().join("playlist-epg-files");
    std::fs::create_dir_all(&base)?;
    // Ids no test database reaches, as the disk is shared with the tests running beside this one
    let old = base.join("playlists-990001-epg.xml.gz");
    let current = base.join(format!(
        "playlists-990001-epg.{}.xml.gz",
        app::playlist::output::epg::CACHE_VERSION
    ));
    std::fs::write(&old, "")?;
    std::fs::write(&current, "")?;

    let result = app.command("app:cleanup-stale-files --dry-run").await;
    result.assert_successful();
    result.assert_output_contains(&format!("Removing file: {}", old.display()));
    result.assert_output_missing(&format!("Removing file: {}", current.display()));

    std::fs::remove_file(old)?;
    std::fs::remove_file(current)?;
    Ok(())
}

#[laravel::test]
async fn answers_the_health_check(app: Application) {
    app.get("/up").await.assert_ok();
}
