//! An episode stream's side effects (the editor's `SeriesFailoverLinker::repairEpisode()` and
//! `QueueEpisodePrefetch`): a played episode with no failovers paired with its series' failover
//! series once per cooldown, writing only its own links, and backups with no episodes yet
//! queued for a metadata fetch.

use app::jobs::ProcessSeriesMetadata;
use app::playlist::series_merge::repair_episode;
use app::support::{app_time, php_cache};
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;

struct Fixture {
    user_id: i64,
    playlist_id: i64,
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
        let playlist_id: i64 = db::table("playlists")
            .insert_get_id(
                Values::new()
                    .set("name", "Provider")
                    .set("uuid", laravel::str::uuid().to_string())
                    .set("user_id", user_id),
                "id",
            )
            .await?;
        Ok(Self { user_id, playlist_id })
    }

    async fn series(&self, name: &str) -> laravel::Result<i64> {
        db::table("series")
            .insert_get_id(
                Values::new()
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id)
                    .set("name", name)
                    .set("import_batch_no", "batch")
                    .set("enabled", true),
                "id",
            )
            .await
    }

    async fn episode(&self, series_id: i64, season: i32, number: i32) -> laravel::Result<i64> {
        let season_id: i64 = db::table("seasons")
            .insert_get_id(
                Values::new()
                    .set("name", format!("Season {season}"))
                    .set("import_batch_no", "batch")
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id)
                    .set("series_id", series_id),
                "id",
            )
            .await?;
        db::table("episodes")
            .insert_get_id(
                Values::new()
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id)
                    .set("series_id", series_id)
                    .set("season_id", season_id)
                    .set("import_batch_no", "batch")
                    .set("enabled", true)
                    .set("season", season)
                    .set("episode_num", number),
                "id",
            )
            .await
    }

    async fn link_series(&self, master: i64, failover: i64, sort: i32) -> laravel::Result<()> {
        db::table("series_failovers")
            .insert(
                Values::new()
                    .set("user_id", self.user_id)
                    .set("series_id", master)
                    .set("series_failover_id", failover)
                    .set("sort", sort),
            )
            .await?;
        Ok(())
    }
}

/// `(failover episode, sort)` of an episode's links.
async fn links(episode_id: i64) -> laravel::Result<Vec<(i64, Option<i32>)>> {
    db::table("episode_failovers")
        .select(["episode_failover_id", "sort"])
        .filter(col("episode_id").eq(episode_id))
        .order_by(col("sort").asc())
        .get()
        .await
}

/// The cooldown keys live in the shared test Redis, and ids repeat between test databases.
async fn forget_cooldowns(episode_ids: &[i64], series_ids: &[i64]) {
    let mut keys: Vec<String> = episode_ids
        .iter()
        .map(|id| format!("series-failover-repair:{id}"))
        .collect();
    keys.extend(series_ids.iter().map(|id| format!("series-failover-fetch:{id}")));
    php_cache::forget_many(&keys).await;
}

#[laravel::test]
async fn pairs_only_the_played_episode_once_per_cooldown(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new().await?;
    let master = fixture.series("Show").await?;
    let first_backup = fixture.series("Show (backup)").await?;
    let second_backup = fixture.series("Show (backup 2)").await?;
    fixture.link_series(master, first_backup, 1).await?;
    fixture.link_series(master, second_backup, 2).await?;
    let played = fixture.episode(master, 1, 1).await?;
    let other = fixture.episode(master, 1, 2).await?;
    let first_match = fixture.episode(first_backup, 1, 1).await?;
    fixture.episode(first_backup, 1, 2).await?;
    let second_match = fixture.episode(second_backup, 1, 1).await?;
    forget_cooldowns(&[played, other], &[first_backup, second_backup]).await;
    let timezone = app_time::timezone(None);

    repair_episode(played, &timezone).await?;

    assert_eq!(
        links(played).await?,
        vec![(first_match, Some(1)), (second_match, Some(2))]
    );
    assert!(links(other).await?.is_empty());

    // Within the cooldown a lost link isn't looked for again
    db::table("episode_failovers")
        .filter(col("episode_id").eq(played))
        .delete()
        .await?;
    repair_episode(played, &timezone).await?;
    assert!(links(played).await?.is_empty());
    Ok(())
}

#[laravel::test]
async fn fetches_a_backup_with_no_episodes_once(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessSeriesMetadata>();
    let fixture = Fixture::new().await?;
    let master = fixture.series("Show").await?;
    let empty_backup = fixture.series("Show (backup)").await?;
    fixture.link_series(master, empty_backup, 1).await?;
    let played = fixture.episode(master, 1, 1).await?;
    let also_played = fixture.episode(master, 1, 2).await?;
    forget_cooldowns(&[played, also_played], &[empty_backup]).await;
    let timezone = app_time::timezone(None);

    repair_episode(played, &timezone).await?;
    repair_episode(also_played, &timezone).await?;

    let pushed = queue.pushed::<ProcessSeriesMetadata>();
    assert_eq!(pushed.len(), 1);
    let job = pushed[0].job();
    assert_eq!(job.series_ids, Some(vec![empty_backup]));
    assert!(!job.notify);
    assert_eq!(job.sync_stream_files, Some(false));
    Ok(())
}

#[laravel::test]
async fn leaves_an_episode_with_failovers_alone(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new().await?;
    let master = fixture.series("Show").await?;
    let backup = fixture.series("Show (backup)").await?;
    fixture.link_series(master, backup, 1).await?;
    let played = fixture.episode(master, 1, 1).await?;
    let linked = fixture.episode(backup, 2, 9).await?;
    fixture.episode(backup, 1, 1).await?;
    db::table("episode_failovers")
        .insert(
            Values::new()
                .set("user_id", fixture.user_id)
                .set("episode_id", played)
                .set("episode_failover_id", linked)
                .set("sort", 5),
        )
        .await?;
    forget_cooldowns(&[played], &[backup]).await;

    repair_episode(played, &app_time::timezone(None)).await?;

    assert_eq!(links(played).await?, vec![(linked, Some(5))]);
    Ok(())
}
