//! Browse Shows: the upcoming shows of the user's guide on the DVR setting's channels, a show's
//! airings, and the Once and Series rules made from them.

use app::jobs::DvrSchedulerTick;
use app::models::User;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use serde_json::json;

/// A series rule's title, mode, new only, channel, priority, paddings and retention.
type SeriesRow = (
    String,
    String,
    bool,
    Option<i64>,
    i16,
    Option<i32>,
    Option<i32>,
    Option<i16>,
);

fn from_now(minutes: i64) -> Timestamp {
    Timestamp::from_second(laravel::now().timestamp().as_second() + minutes * 60).expect("a timestamp")
}

async fn user(email: &str, permissions: serde_json::Value) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", false)
                .set("permissions", permissions)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn programme(epg: i64, channel: &str, title: &str, minutes: i64) -> laravel::Result<i64> {
    db::table("epg_programmes")
        .insert_get_id(
            Values::new()
                .set("epg_id", epg)
                .set("epg_channel_id", channel)
                .set("title", title)
                .set("category", "News")
                .set("start_time", from_now(minutes))
                .set("end_time", from_now(minutes + 90)),
            "id",
        )
        .await
}

#[laravel::test]
async fn shows_are_browsed_and_recorded(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DvrSchedulerTick>();
    let bob = user("bob@example.com", json!(["use_dvr"])).await?;
    let eve = user("eve@example.com", json!([])).await?;
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", bob.id),
            "id",
        )
        .await?;
    let setting: i64 = db::table("dvr_settings")
        .insert_get_id(
            Values::new()
                .set("user_id", bob.id)
                .set("playlist_id", playlist)
                .set("storage_disk", "dvr")
                .set("enabled", true),
            "id",
        )
        .await?;
    // Unmapped, so its tvg-id finds its guide data
    let channel: i64 = db::table("channels")
        .insert_get_id(
            Values::new()
                .set("title", "News HD")
                .set("name", "News HD")
                .set("stream_id", "news.us")
                .set("enabled", true)
                .set("user_id", bob.id)
                .set("playlist_id", playlist)
                .set("import_batch_no", "browse"),
            "id",
        )
        .await?;
    let epg: i64 = db::table("epgs")
        .insert_get_id(Values::new().set("name", "Guide").set("user_id", bob.id), "id")
        .await?;
    let next = programme(epg, "news.us", "Evening News", 60).await?;
    programme(epg, "news.us", "Evening News", 60 * 24).await?;
    programme(epg, "news.us", "Morning Show", 120).await?;
    // Gone, not on the playlist, or too far ahead
    programme(epg, "news.us", "Last Night", -180).await?;
    programme(epg, "sports.us", "Big Game", 30).await?;
    programme(epg, "news.us", "Far Off", 60 * 24 * 20).await?;

    app.get("/browse-shows").acting_as(&eve).await.assert_forbidden();

    // Nothing until a search, with the first setting picked
    app.get("/browse-shows")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("browse-shows/Index")
        .equals("browse.dvr_setting_id", setting)
        .equals("browse.settings.0.label", "Provider")
        .equals("browse.days", 14)
        .has_count("browse.shows", 0);

    app.get("/browse-shows?searched=1")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("browse.total", 2)
        .equals("browse.shows.0.title", "Evening News")
        .equals("browse.shows.0.airing_count", 2)
        .equals("browse.shows.0.has_series_rule", false)
        .equals("browse.shows.1.title", "Morning Show");
    app.get("/browse-shows?searched=1&keyword=morning")
        .acting_as(&bob)
        .await
        .assert_inertia()
        .equals("browse.total", 1)
        .equals("browse.shows.0.title", "Morning Show");

    app.get("/browse-shows/show?title=Evening%20News")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_json_path("show.airings.0.id", next)
        .assert_json_path("show.airings.0.channel_name", "news.us")
        .assert_json_path("show.airings.0.duration_human", "1hr 30min")
        .assert_json_path("source_channel_id", channel)
        .assert_json_path("source_channel_name", "News HD");
    app.get("/browse-shows/channels?search=news")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_json_path("0.label", "News HD");

    // A Once rule for the airing, on its channel, and only one
    app.post("/browse-shows/record-once")
        .acting_as(&bob)
        .json(json!({"programme_id": next}))
        .await
        .assert_redirect();
    app.post("/browse-shows/record-next")
        .acting_as(&bob)
        .json(json!({"title": "Evening News"}))
        .await
        .assert_redirect();
    let once: Vec<(Option<i64>, Option<String>)> = db::table("dvr_recording_rules")
        .select(["channel_id", "programme_id"])
        .filter(col("type").eq("once"))
        .get()
        .await?;
    assert_eq!(once, vec![(Some(channel), Some(next.to_string()))]);

    // A Series rule with the setting's defaults, following the show's channel
    app.post("/browse-shows/record-series")
        .acting_as(&bob)
        .json(json!({"title": "Evening News", "defaults": true}))
        .await
        .assert_redirect();
    let (mode, source, key): (String, Option<i64>, Option<String>) = db::table("dvr_recording_rules")
        .select(["series_mode", "source_channel_id", "series_key"])
        .filter(col("type").eq("series"))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(mode, "unique_se");
    assert_eq!(source, Some(channel));
    assert_eq!(key, Some(format!("setting:{setting}|title:evening news")));

    // Only on a channel of the setting's playlist
    let other: i64 = db::table("channels")
        .insert_get_id(
            Values::new()
                .set("title", "Eve's")
                .set("name", "eve.us")
                .set("user_id", eve.id),
            "id",
        )
        .await?;
    app.post("/browse-shows/record-series")
        .acting_as(&bob)
        .json(json!({"title": "Morning Show", "channel": other}))
        .await
        .assert_not_found();

    // A second one is refused, and the Advanced options make another show's
    app.post("/browse-shows/record-series")
        .acting_as(&bob)
        .json(json!({"title": "Evening News", "new_only": true}))
        .await
        .assert_redirect();
    app.post("/browse-shows/record-series")
        .acting_as(&bob)
        .json(json!({
            "title": "Morning Show",
            "new_only": true,
            "channel": -1,
            "priority": 70,
            "start_amount": 2,
            "start_unit": "min",
            "start_direction": "extend",
            "end_amount": 30,
            "end_unit": "sec",
            "end_direction": "trim",
            "keep_last": 5,
        }))
        .await
        .assert_redirect();
    let series: Vec<SeriesRow> = db::table("dvr_recording_rules")
        .select([
            "series_title",
            "series_mode",
            "new_only",
            "channel_id",
            "priority",
            "start_early_seconds",
            "end_late_seconds",
            "keep_last",
        ])
        .filter(col("type").eq("series"))
        .order_by(col("id").asc())
        .get()
        .await?;
    assert_eq!(series.len(), 2);
    assert_eq!(
        series[1],
        (
            "Morning Show".into(),
            "new_flag".into(),
            true,
            None,
            70,
            Some(120),
            Some(-30),
            Some(5)
        )
    );

    app.get("/browse-shows?searched=1")
        .acting_as(&bob)
        .await
        .assert_inertia()
        .equals("browse.shows.0.has_series_rule", true)
        .equals("browse.shows.0.has_once_rule", true);
    queue.assert_pushed::<DvrSchedulerTick>();
    Ok(())
}
