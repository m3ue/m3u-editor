//! Movies whose sync location can't be created: the sync goes on with the others, and says so
//! instead of reporting success (#1985).

use app::playlist::strm_finish::{self, Context, Kind};
use app::playlist::strm_sync::{VodOptions, sync_vod};
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

#[laravel::test]
async fn a_sync_location_that_cant_be_created_is_reported(_app: Application) -> laravel::Result<()> {
    let _queue = laravel::queue::fake();
    let _broadcast = laravel::broadcast::fake();
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    let playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user_id),
            "id",
        )
        .await?;
    let root = std::env::temp_dir().join(laravel::str::uuid().to_string());
    std::fs::create_dir_all(&root)?;
    // A file where the folder should be
    let blocked = root.join("blocked");
    std::fs::write(&blocked, "")?;
    let mut movies = Vec::new();
    for title in ["First", "Second"] {
        let id: i64 = db::table("channels")
            .insert_get_id(
                Values::new()
                    .set("name", title)
                    .set("title", title)
                    .set("url", format!("http://203.0.113.10/{title}.mp4"))
                    .set("is_vod", true)
                    .set("enabled", true)
                    .set("user_id", user_id)
                    .set("playlist_id", playlist_id),
                "id",
            )
            .await?;
        movies.push(id);
    }
    let options: VodOptions = serde_json::from_value(json!({
        "playlist_id": playlist_id,
        "user_id": user_id,
        "global_setting_id": 1,
        "stream_file_settings": {"1": {
            "enabled": true,
            "sync_location": blocked.display().to_string(),
            "url_type": "original",
            "path_structure": [],
            "filename_metadata": [],
        }},
        "proxy_url_prefix": "http://203.0.113.10/",
    }))?;
    let context = Context::from_value(&json!({}));
    let bell = async || -> laravel::Result<Vec<String>> {
        let rows: Vec<Value> = db::table("notifications")
            .order_by(col("created_at").asc())
            .pluck("data")
            .await?;
        Ok(rows
            .iter()
            .map(|data| {
                let data = data
                    .as_str()
                    .map_or_else(|| data.clone(), |text| json!(serde_json::from_str::<Value>(text).ok()));
                data["title"].as_str().unwrap_or_default().to_owned()
            })
            .collect())
    };

    let counts = sync_vod(&options, &TimeZone::UTC).await?;
    assert_eq!((counts.total, counts.blocked.count), (2, 2));
    assert!(counts.blocked.is_total());
    strm_finish::completed(Kind::Vod, playlist_id, &[], &counts.blocked, &context).await?;
    assert_eq!(bell().await?, ["STRM File Sync Failed"]);
    db::table("notifications").delete().await?;

    // One movie has a location of its own that works
    db::table("channels")
        .filter(col("id").eq(movies[0]))
        .update(Values::new().set("sync_location", root.join("other").display().to_string()))
        .await?;
    let counts = sync_vod(&options, &TimeZone::UTC).await?;
    assert_eq!(counts.blocked.count, 1);
    assert!(!counts.blocked.is_total());
    assert!(root.join("other/First.strm").is_file());
    strm_finish::completed(Kind::Vod, playlist_id, &[], &counts.blocked, &context).await?;
    assert_eq!(bell().await?, ["STRM File Sync Incomplete"]);
    db::table("notifications").delete().await?;

    std::fs::remove_file(&blocked)?;
    let counts = sync_vod(&options, &TimeZone::UTC).await?;
    assert_eq!(counts.blocked.count, 0);
    assert!(root.join("blocked/Second.strm").is_file());
    strm_finish::completed(Kind::Vod, playlist_id, &[], &counts.blocked, &context).await?;
    assert_eq!(bell().await?, ["STRM File Sync Completed"]);
    std::fs::remove_dir_all(root)?;
    Ok(())
}
