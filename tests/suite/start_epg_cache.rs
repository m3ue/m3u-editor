//! An EPG cache rebuild's start (the editor's `GenerateEpgCache` job, now `StartEpgCache`): a
//! merged EPG has no cache, a missing XMLTV file fails the cache, otherwise the cache is cleared
//! and its build queued with the progress plan (a DVR-enabled playlist's channels on the EPG
//! reserve the end of the bar for the DVR rows), whichever type the EPG's uuid column has.

use app::jobs::{GenerateEpgCache, StartEpgCache};
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;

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
                .set("password", "secret")
                // Only an admin's EPG may name a local file
                .set("is_admin", true),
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
                .set("is_cached", true)
                .set("cache_progress", 100)
                .set("channel_count", 12)
                .set("programme_count", 3400),
            "id",
        )
        .await?;
    Ok(Fixture {
        user_id,
        epg_id,
        uuid: uuid.to_string(),
    })
}

/// An XMLTV file at a local path, as an EPG's URL may name one.
fn xmltv(name: &str) -> laravel::Result<String> {
    let path = std::env::temp_dir().join(format!("{name}.xml"));
    std::fs::write(&path, "<tv></tv>")?;
    Ok(path.display().to_string())
}

async fn state(fixture: &Fixture) -> laravel::Result<(String, bool, f64, Option<String>)> {
    Ok(db::table("epgs")
        .select(["status", "is_cached", "cache_progress", "processing_phase"])
        .filter(col("id").eq(fixture.epg_id))
        .first()
        .await?
        .expect("the EPG"))
}

#[laravel::test]
async fn queues_the_build_with_the_cache_cleared(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<GenerateEpgCache>();
    let file = xmltv(&laravel::str::uuid().to_string())?;
    let fixture = fixture(Values::new().set("url", file.as_str())).await?;

    StartEpgCache {
        uuid: fixture.uuid.clone(),
        notify: true,
    }
    .dispatch_sync()
    .await?;

    assert_eq!(
        state(&fixture).await?,
        ("processing".into(), false, 0.0, Some("cache".into()))
    );
    let pushed = queue.pushed::<GenerateEpgCache>();
    assert_eq!(pushed.len(), 1);
    let build = pushed[0].job();
    assert_eq!(build.epg_id, fixture.epg_id);
    assert_eq!(build.file.display().to_string(), file);
    assert!(build.cache_root.ends_with(format!("epg-cache/{}", fixture.uuid)));
    assert_eq!(
        (build.progress_ceiling, build.total_channels, build.total_programmes),
        (99, 12, 3400)
    );
    assert_eq!(build.context["has_dvr"], json!(false));
    assert_eq!(build.context["notify"], json!(true));
    assert!(
        build.context["started_at"]
            .as_f64()
            .is_some_and(|started| started > 0.0)
    );
    std::fs::remove_file(file)?;
    Ok(())
}

#[laravel::test]
async fn a_users_local_path_is_never_cached(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<GenerateEpgCache>();
    let file = xmltv(&laravel::str::uuid().to_string())?;
    let fixture = fixture(Values::new().set("url", file.as_str())).await?;
    db::table("users")
        .filter(col("id").eq(fixture.user_id))
        .update(Values::new().set("is_admin", false))
        .await?;

    StartEpgCache {
        uuid: fixture.uuid.clone(),
        notify: true,
    }
    .dispatch_sync()
    .await?;

    assert_eq!(state(&fixture).await?.0, "failed");
    queue.assert_not_pushed::<GenerateEpgCache>();
    std::fs::remove_file(file)?;
    Ok(())
}

#[laravel::test]
async fn reserves_the_dvr_phase_for_a_dvr_enabled_playlist(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<GenerateEpgCache>();
    let file = xmltv(&laravel::str::uuid().to_string())?;
    let fixture = fixture(Values::new().set("url", file.as_str())).await?;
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
    db::table("dvr_settings")
        .insert(
            Values::new()
                .set("user_id", fixture.user_id)
                .set("playlist_id", playlist_id)
                .set("enabled", true),
        )
        .await?;

    StartEpgCache {
        uuid: fixture.uuid.clone(),
        notify: false,
    }
    .dispatch_sync()
    .await?;

    let pushed = queue.pushed::<GenerateEpgCache>();
    let build = pushed[0].job();
    assert_eq!(build.progress_ceiling, 60);
    assert_eq!(build.context["has_dvr"], json!(true));
    assert_eq!(build.context["notify"], json!(false));
    std::fs::remove_file(file)?;
    Ok(())
}

#[laravel::test]
async fn fails_the_cache_without_its_xmltv_file(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<GenerateEpgCache>();
    let fixture = fixture(Values::new().set("url", "/nowhere/epg.xml")).await?;

    StartEpgCache {
        uuid: fixture.uuid.clone(),
        notify: true,
    }
    .dispatch_sync()
    .await?;

    assert_eq!(state(&fixture).await?, ("failed".into(), false, 100.0, None));
    queue.assert_not_pushed::<GenerateEpgCache>();
    let titles: Vec<String> = db::table("notifications")
        .select([db::raw!("data::json->>'title'").alias("title")])
        .filter(col("notifiable_id").eq(fixture.user_id))
        .pluck("title")
        .await?;
    assert_eq!(titles, vec!["Error creating cache for \"Guide\"".to_string()]);
    Ok(())
}

#[laravel::test]
async fn leaves_a_merged_epg_uncached(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<GenerateEpgCache>();
    let fixture = fixture(Values::new().set("is_merged", true)).await?;

    StartEpgCache {
        uuid: fixture.uuid.clone(),
        notify: true,
    }
    .dispatch_sync()
    .await?;

    assert_eq!(state(&fixture).await?, ("completed".into(), false, 0.0, None));
    queue.assert_not_pushed::<GenerateEpgCache>();
    Ok(())
}

/// An install upgraded from an old database may keep `epgs.uuid` as the `varchar` its
/// migrations made (a new one's is a `uuid`), which a `uuid` value can't be compared with.
#[laravel::test]
async fn finds_an_epg_whose_uuid_column_is_text(_app: Application) -> laravel::Result<()> {
    laravel::db::default_connection()?
        .query(laravel::db::AssertSqlSafe(
            "ALTER TABLE epgs ALTER COLUMN uuid TYPE varchar(255) USING uuid::text".to_owned(),
        ))
        .unprepared()
        .await?;
    let queue = queue::fake().only::<GenerateEpgCache>();
    let file = xmltv(&laravel::str::uuid().to_string())?;
    let fixture = fixture(Values::new().set("url", file.as_str())).await?;

    StartEpgCache {
        uuid: fixture.uuid.clone(),
        notify: true,
    }
    .dispatch_sync()
    .await?;

    assert_eq!(
        state(&fixture).await?,
        ("processing".into(), false, 0.0, Some("cache".into()))
    );
    queue.assert_pushed::<GenerateEpgCache>();
    Ok(())
}
