//! The end of an EPG cache rebuild (the editor's `EpgCacheGenerated` and
//! `EpgDvrProgrammesPopulated`): the metadata written and the EPG flagged as cached, then either
//! the cache completed (the owner told, the playlists' DVR rules rescanned, the plugin hook
//! fired) or, for a DVR guide, the DVR rows populated first, which complete it.

use std::path::PathBuf;

use app::dvr::scheduler::Owners;
use app::jobs::{DvrDeepScan, GenerateEpgCache, PopulateDvrProgrammes, deep_scan_lock};
use app::support::{php_cache::CacheLock, plugin_hooks};
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;

/// The plugin hooks fake is process-wide, so these tests take turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Fixture {
    user_id: i64,
    epg_id: i64,
    uuid: String,
    cache_root: PathBuf,
}

async fn fixture() -> laravel::Result<Fixture> {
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
            Values::new()
                .set("name", "Guide")
                .set("uuid", uuid)
                .set("user_id", user_id)
                .set("status", "processing")
                .set("processing_phase", "cache")
                .set("is_cached", false)
                .set("cache_progress", 0)
                .set("cache_time", 12.5),
            "id",
        )
        .await?;
    Ok(Fixture {
        user_id,
        epg_id,
        cache_root: std::env::temp_dir().join(format!("epg-cache-finished/{uuid}")),
        uuid: uuid.to_string(),
    })
}

/// A playlist whose channel maps to the EPG's guide.
async fn mapped_playlist(fixture: &Fixture) -> laravel::Result<i64> {
    let playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid())
                .set("user_id", fixture.user_id),
            "id",
        )
        .await?;
    let epg_channel_id: i64 = db::table("epg_channels")
        .insert_get_id(
            Values::new()
                .set("name", "News")
                .set("channel_id", "news.example")
                .set("epg_id", fixture.epg_id)
                .set("user_id", fixture.user_id),
            "id",
        )
        .await?;
    db::table("channels")
        .insert(
            Values::new()
                .set("name", "News")
                .set("user_id", fixture.user_id)
                .set("playlist_id", playlist_id)
                .set("epg_channel_id", epg_channel_id),
        )
        .await?;
    Ok(playlist_id)
}

fn build(fixture: &Fixture, has_dvr: bool, notify: bool) -> GenerateEpgCache {
    GenerateEpgCache {
        epg_id: fixture.epg_id,
        uuid: fixture.uuid.clone(),
        file: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tests/Fixtures/epg-cache-parity/guide.xml"),
        cache_root: fixture.cache_root.clone(),
        timezone: "UTC".into(),
        progress_ceiling: if has_dvr { 60 } else { 99 },
        total_channels: 0,
        total_programmes: 100,
        context: json!({ "has_dvr": has_dvr, "notify": notify, "started_at": 1.0 }),
    }
}

async fn state(fixture: &Fixture) -> laravel::Result<(String, bool, f64, Option<String>, f64)> {
    Ok(db::table("epgs")
        .select([
            "status",
            "is_cached",
            "cache_progress",
            "processing_phase",
            "cache_time",
        ])
        .filter(col("id").eq(fixture.epg_id))
        .first()
        .await?
        .expect("the EPG"))
}

async fn titles(fixture: &Fixture) -> laravel::Result<Vec<String>> {
    db::table("notifications")
        .select([db::raw!("data::json->>'title'").alias("title")])
        .filter(col("notifiable_id").eq(fixture.user_id))
        .pluck("title")
        .await
}

#[laravel::test]
async fn completes_the_cache_and_rescans_the_playlists_dvr_rules(_app: Application) -> laravel::Result<()> {
    let _serial = SERIAL.lock().await;
    let queue = queue::fake().only::<DvrDeepScan>();
    let hooks = plugin_hooks::fake();
    let fixture = fixture().await?;
    let playlist_id = mapped_playlist(&fixture).await?;
    let lock = deep_scan_lock(&Owners {
        playlist_ids: vec![playlist_id],
        custom_playlist_ids: vec![],
        merged_playlist_ids: vec![],
    });
    CacheLock::force_release(&lock).await;

    build(&fixture, false, true).dispatch_sync().await?;

    let (status, is_cached, progress, phase, cache_time) = state(&fixture).await?;
    assert_eq!(
        (status.as_str(), is_cached, progress, phase),
        ("completed", true, 100.0, None)
    );
    assert!(cache_time > 1.0);
    let metadata: serde_json::Value =
        serde_json::from_slice(&std::fs::read(fixture.cache_root.join("v2/metadata.json"))?)?;
    assert_eq!(metadata["cache_version"], json!("v2"));
    assert_eq!(metadata["epg_uuid"], json!(fixture.uuid));
    let (channels, programmes): (i32, i32) = db::table("epgs")
        .select(["channel_count", "programme_count"])
        .filter(col("id").eq(fixture.epg_id))
        .first()
        .await?
        .expect("the EPG");
    assert_eq!(
        (json!(channels), json!(programmes)),
        (metadata["total_channels"].clone(), metadata["total_programmes"].clone())
    );
    assert_eq!(titles(&fixture).await?, ["EPG cache created for \"Guide\""]);
    queue.assert_pushed_where::<DvrDeepScan>(|scan| scan.playlist_ids == [playlist_id]);
    let fired = hooks.take();
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0]["hook"], json!("epg.cache.generated"));
    assert_eq!(
        fired[0]["payload"],
        json!({ "epg_id": fixture.epg_id, "playlist_ids": [playlist_id], "user_id": fixture.user_id })
    );

    CacheLock::force_release(&lock).await;
    std::fs::remove_dir_all(&fixture.cache_root)?;
    Ok(())
}

#[laravel::test]
async fn populates_the_dvr_programmes_before_completing(_app: Application) -> laravel::Result<()> {
    let _serial = SERIAL.lock().await;
    let queue = queue::fake().only::<PopulateDvrProgrammes>();
    let _hooks = plugin_hooks::fake();
    let fixture = fixture().await?;

    build(&fixture, true, true).dispatch_sync().await?;

    // The metadata is in; the cache completes once the DVR rows are
    let (status, is_cached, progress, _, _) = state(&fixture).await?;
    assert_eq!((status.as_str(), is_cached, progress), ("processing", true, 60.0));
    assert!(titles(&fixture).await?.is_empty());
    let pushed = queue.pushed::<PopulateDvrProgrammes>();
    assert_eq!(pushed.len(), 1);
    let populate = pushed[0].job();
    assert_eq!(populate.store, fixture.cache_root.join("v2/programmes.sqlite"));
    assert_eq!(populate.context["notify"], json!(true));
    let populate = PopulateDvrProgrammes {
        epg_id: populate.epg_id,
        store: populate.store.clone(),
        timezone: populate.timezone.clone(),
        estimated_total: populate.estimated_total,
        context: populate.context.clone(),
    };
    drop(pushed);
    drop(queue);

    populate.dispatch_sync().await?;

    let (status, _, progress, phase, cache_time) = state(&fixture).await?;
    assert_eq!((status.as_str(), progress, phase), ("completed", 100.0, None));
    assert!(cache_time > 1.0);
    assert_eq!(titles(&fixture).await?, ["EPG cache created for \"Guide\""]);

    std::fs::remove_dir_all(&fixture.cache_root)?;
    Ok(())
}

#[laravel::test]
async fn only_completes_the_progress_when_the_dvr_rows_were_repopulated_alone(
    _app: Application,
) -> laravel::Result<()> {
    let _serial = SERIAL.lock().await;
    let queue = queue::fake().only::<PopulateDvrProgrammes>();
    let _hooks = plugin_hooks::fake();
    let fixture = fixture().await?;
    build(&fixture, true, false).dispatch_sync().await?;
    let populate = queue.pushed::<PopulateDvrProgrammes>()[0].job().store.clone();
    drop(queue);

    PopulateDvrProgrammes {
        epg_id: fixture.epg_id,
        store: populate,
        timezone: "UTC".into(),
        estimated_total: 0,
        context: json!({ "has_dvr": true, "notify": false, "started_at": 1.0, "standalone": true }),
    }
    .dispatch_sync()
    .await?;

    let (status, _, progress, _, cache_time) = state(&fixture).await?;
    assert_eq!((status.as_str(), progress, cache_time), ("processing", 100.0, 12.5));

    std::fs::remove_dir_all(&fixture.cache_root)?;
    Ok(())
}
