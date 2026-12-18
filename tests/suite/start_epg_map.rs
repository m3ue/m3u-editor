//! An EPG map run's start (the editor's `MapPlaylistChannelsToEpg` for a map the panel runs,
//! now `StartEpgMap`): the map claimed and renamed, its channels counted, and the mapping
//! queued with the channels still to map; a run already in progress, a restart since it was
//! queued, or a map with nothing to map stops it. The epg-mapping parity suite compares what
//! it queues with the editor's job.

use app::jobs::{MapEpgChannels, StartEpgMap};
use app::playlist::sync_reset;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;

struct Fixture {
    user_id: i64,
    epg_id: i64,
    playlist_id: i64,
    epg_channel_id: i64,
}

impl Fixture {
    async fn new() -> laravel::Result<Self> {
        let user_id: i64 = db::table("users")
            .insert_get_id(
                Values::new()
                    .set("name", "owner")
                    .set("email", laravel::str::uuid().to_string() + "@example.test")
                    .set("password", "secret"),
                "id",
            )
            .await?;
        let epg_id: i64 = db::table("epgs")
            .insert_get_id(
                Values::new()
                    .set("name", "Guide")
                    .set("uuid", laravel::str::uuid())
                    .set("user_id", user_id),
                "id",
            )
            .await?;
        let playlist_id: i64 = db::table("playlists")
            .insert_get_id(
                Values::new()
                    .set("name", "Provider")
                    .set("uuid", laravel::str::uuid())
                    .set("user_id", user_id),
                "id",
            )
            .await?;
        let epg_channel_id: i64 = db::table("epg_channels")
            .insert_get_id(
                Values::new()
                    .set("name", "News")
                    .set("channel_id", "news.example")
                    .set("epg_id", epg_id)
                    .set("user_id", user_id),
                "id",
            )
            .await?;
        Ok(Self {
            user_id,
            epg_id,
            playlist_id,
            epg_channel_id,
        })
    }

    async fn group(&self, name: &str) -> laravel::Result<i64> {
        db::table("groups")
            .insert_get_id(
                Values::new()
                    .set("name", name)
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id),
                "id",
            )
            .await
    }

    async fn channel(&self, attributes: Values) -> laravel::Result<i64> {
        db::table("channels")
            .insert_get_id(
                attributes
                    .set("name", "Channel")
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id),
                "id",
            )
            .await
    }

    async fn map(&self, attributes: Values) -> laravel::Result<i64> {
        db::table("epg_maps")
            .insert_get_id(
                attributes
                    .set("name", "Old name")
                    .set("uuid", laravel::str::uuid())
                    .set("user_id", self.user_id)
                    .set("epg_id", self.epg_id)
                    .set("playlist_id", self.playlist_id)
                    .set("status", "processing"),
                "id",
            )
            .await
    }

    fn start(&self, map_id: i64, playlist_id: Option<i64>) -> StartEpgMap {
        StartEpgMap {
            epg_id: self.epg_id,
            playlist_id,
            epg_map_id: map_id,
            queued_at: laravel::time::Timestamp::now().as_microsecond() as f64 / 1_000_000.0,
        }
    }
}

async fn map_row(map_id: i64) -> laravel::Result<(String, String, f64, bool, Option<i64>, Option<i64>)> {
    Ok(db::table("epg_maps")
        .select([
            "name",
            "status",
            "progress",
            "processing",
            "total_channel_count",
            "current_mapped_count",
        ])
        .filter(col("id").eq(map_id))
        .first()
        .await?
        .expect("the map"))
}

#[laravel::test]
async fn queues_the_unmapped_channels_in_the_maps_groups(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<MapEpgChannels>();
    let fixture = Fixture::new().await?;
    let news = fixture.group("News").await?;
    let sports = fixture.group("Sports").await?;
    let unmapped = fixture.channel(Values::new().set("group_id", news)).await?;
    fixture
        .channel(
            Values::new()
                .set("group_id", news)
                .set("epg_channel_id", fixture.epg_channel_id),
        )
        .await?;
    // Left out: another group, a movie and a channel kept out of mapping
    fixture.channel(Values::new().set("group_id", sports)).await?;
    fixture
        .channel(Values::new().set("group_id", news).set("is_vod", true))
        .await?;
    fixture
        .channel(Values::new().set("group_id", news).set("epg_map_enabled", false))
        .await?;
    let map_id = fixture
        .map(
            Values::new()
                .set("group_ids", json!([news]))
                .set("settings", json!({"use_regex": true})),
        )
        .await?;

    fixture.start(map_id, Some(fixture.playlist_id)).dispatch_sync().await?;

    assert_eq!(
        map_row(map_id).await?,
        (
            "Guide -> Provider mapping".into(),
            "processing".into(),
            3.0,
            true,
            Some(2),
            Some(1)
        )
    );
    let pushed = queue.pushed::<MapEpgChannels>();
    assert_eq!(pushed.len(), 1);
    let mapping = pushed[0].job();
    assert_eq!(mapping.options.map_id, map_id);
    assert_eq!(mapping.options.channel_ids, vec![unmapped]);
    assert_eq!(mapping.options.total_channels, 1);
    assert_eq!(mapping.options.settings, json!({"use_regex": true}));
    let uuid: String = db::table("epg_maps")
        .select([db::raw!("uuid::text").alias("uuid")])
        .filter(col("id").eq(map_id))
        .value("uuid")
        .await?
        .expect("the batch");
    assert_eq!(mapping.options.batch_no, uuid);
    assert_eq!(mapping.context["batch_no"], json!(uuid));
    assert_eq!(mapping.context["channel_count"], json!(1));
    Ok(())
}

#[laravel::test]
async fn overrides_mapped_hand_picked_channels(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<MapEpgChannels>();
    let fixture = Fixture::new().await?;
    let mapped = fixture
        .channel(Values::new().set("epg_channel_id", fixture.epg_channel_id))
        .await?;
    let unmapped = fixture.channel(Values::new()).await?;
    fixture.channel(Values::new()).await?;
    let map_id = fixture
        .map(
            Values::new()
                .set("channels", json!([mapped, unmapped]))
                .set("override", true),
        )
        .await?;

    fixture.start(map_id, Some(fixture.playlist_id)).dispatch_sync().await?;

    let pushed = queue.pushed::<MapEpgChannels>();
    let mut channel_ids = pushed[0].job().options.channel_ids.clone();
    channel_ids.sort_unstable();
    assert_eq!(channel_ids, vec![mapped, unmapped]);
    assert_eq!(pushed[0].job().options.settings, json!({}));
    Ok(())
}

#[laravel::test]
async fn leaves_a_map_already_running(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<MapEpgChannels>();
    let fixture = Fixture::new().await?;
    fixture.channel(Values::new()).await?;
    let map_id = fixture.map(Values::new().set("processing", true)).await?;

    fixture.start(map_id, Some(fixture.playlist_id)).dispatch_sync().await?;

    assert_eq!(map_row(map_id).await?.0, "Old name");
    queue.assert_not_pushed::<MapEpgChannels>();
    Ok(())
}

#[laravel::test]
async fn skips_a_run_the_map_was_restarted_after(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<MapEpgChannels>();
    let fixture = Fixture::new().await?;
    fixture.channel(Values::new()).await?;
    // The reset lives in Redis, which the tests share: an id no other test's map has
    let map_id = fixture.map(Values::new().set("id", 900_001)).await?;
    let start = fixture.start(map_id, Some(fixture.playlist_id));
    // Restarted after it was queued, not in the same microsecond
    laravel::task::sleep(std::time::Duration::from_millis(2)).await;
    sync_reset::record_reset("EpgMap", map_id).await?;

    start.dispatch_sync().await?;

    assert_eq!(map_row(map_id).await?.0, "Old name");
    queue.assert_not_pushed::<MapEpgChannels>();
    Ok(())
}

#[laravel::test]
async fn fails_a_map_with_nothing_to_map(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<MapEpgChannels>();
    let fixture = Fixture::new().await?;
    let map_id = fixture.map(Values::new()).await?;

    fixture.start(map_id, None).dispatch_sync().await?;

    let (name, status, progress, processing, total, mapped) = map_row(map_id).await?;
    assert_eq!(
        (name.as_str(), status.as_str(), progress, processing, total, mapped),
        ("Guide custom channel mapping", "failed", 100.0, false, Some(0), Some(0))
    );
    queue.assert_not_pushed::<MapEpgChannels>();
    let titles: Vec<String> = db::table("notifications")
        .select([db::raw!("data::json->>'title'").alias("title")])
        .filter(col("notifiable_id").eq(fixture.user_id))
        .pluck("title")
        .await?;
    assert_eq!(
        titles,
        vec!["Error processing \"Guide custom channel mapping\"".to_string()]
    );
    Ok(())
}
