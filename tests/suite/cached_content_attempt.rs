//! A cached content download's attempts (the editor's `DownloadCachedContentFile`, now
//! `DownloadCachedContentFile` and its transfer's end): the claim and hand-off with the
//! playlist's lock held, a busy playlist waiting, the day's limit, and after the transfer the
//! lock released, a cancellation cleared and a failure tried again after its backoff. The
//! transfer itself is checked by the cached-content parity suite.
//!
//! Each test has its own playlist and row ids: the locks and flags live in Redis, which the
//! tests share.

use app::jobs::DownloadCachedContentFile;
use app::media::cached_content::Outcome;
use app::media::cached_content_attempt::{self as attempts, Attempt, Context, Next};
use app::support::app_time;
use app::support::php_cache::{self, CacheLock};
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;

struct Row {
    id: i64,
    playlist_id: i64,
}

impl Row {
    /// A Pending row for a new movie on playlist `id`, its own id `id` too.
    async fn new(id: i64, channel: Values, playlist: Values) -> laravel::Result<Self> {
        let user_id: i64 = db::table("users")
            .insert_get_id(
                Values::new()
                    .set("name", "owner")
                    .set("email", format!("owner{id}@example.test"))
                    .set("password", "secret"),
                "id",
            )
            .await?;
        // Caching on (the migrations may have seeded the setting off)
        db::table("settings")
            .filter(col("group").eq("general") & col("name").eq("enable_cache"))
            .delete()
            .await?;
        db::table("settings")
            .upsert(
                vec![
                    Values::new()
                        .set("group", "general")
                        .set("name", "enable_cache")
                        .set("payload", db::raw!("'true'::json")),
                ],
                ["group", "name"],
                ["payload", "locked"],
            )
            .await?;
        db::table("playlists")
            .insert(
                playlist
                    .set("id", id)
                    .set("name", "Provider")
                    .set("uuid", laravel::str::uuid().to_string())
                    .set("user_id", user_id),
            )
            .await?;
        let channel_id: i64 = db::table("channels")
            .insert_get_id(
                channel
                    .set("user_id", user_id)
                    .set("playlist_id", id)
                    .set("title", "Movie")
                    .set("is_vod", true)
                    .set("url", "http://93.184.216.34/movies/source.mkv"),
                "id",
            )
            .await?;
        db::table("cached_content_files")
            .insert(
                Values::new()
                    .set("id", id)
                    .set("uuid", format!("00000000-0000-4000-8000-{id:012}"))
                    .set("user_id", user_id)
                    .set("playlist_id", id)
                    .set("cacheable_type", "App\\Models\\Channel")
                    .set("cacheable_id", channel_id)
                    .set("content_type", "movie")
                    .set("content_fingerprint", format!("movie:{id}"))
                    .set("status", "pending"),
            )
            .await?;
        let row = Self { id, playlist_id: id };
        row.reset().await;
        Ok(row)
    }

    async fn reset(&self) {
        CacheLock::force_release(&attempts::lock_key(Some(self.playlist_id))).await;
        php_cache::forget_many(&[format!("cached-content:cancel:{}", self.id)]).await;
    }

    async fn status(&self) -> laravel::Result<(String, Option<String>, i32)> {
        db::table("cached_content_files")
            .select(["status", "last_error_message", "failure_count"])
            .filter(col("id").eq(self.id))
            .first()
            .await
            .map(Option::unwrap)
    }

    async fn set(&self, values: Values) -> laravel::Result<()> {
        db::table("cached_content_files")
            .filter(col("id").eq(self.id))
            .update(values)
            .await?;
        Ok(())
    }

    fn lock_key(&self) -> String {
        attempts::lock_key(Some(self.playlist_id))
    }

    /// The transfer's context, holding the playlist's lock.
    async fn holding(&self, exceptions: i64) -> Context {
        let lock = CacheLock::try_acquire(&self.lock_key(), 60).await.expect("the lock");
        Context {
            file_id: self.id,
            lock_key: self.lock_key(),
            lock_owner: lock.owner().to_owned(),
            exceptions,
            give_up_at: Some(app_time::instant().as_second() + 3600),
        }
    }
}

fn failed(message: &str, retry: bool) -> laravel::Result<Outcome> {
    Ok(Outcome {
        status: "failed".into(),
        message: Some(message.into()),
        retry,
    })
}

#[laravel::test]
async fn hands_off_the_custom_url_with_the_playlists_user_agent(_app: Application) -> laravel::Result<()> {
    let row = Row::new(
        920_001,
        Values::new().set("url_custom", "http://93.184.216.35/override"),
        Values::new().set("user_agent", "MyPlayer/1.0"),
    )
    .await?;
    db::table("channels")
        .filter(col("playlist_id").eq(row.playlist_id))
        .update(Values::new().set("container_extension", "MKV"))
        .await?;

    let next = Attempt::first(row.id).run(&[], &app_time::timezone(None)).await?;

    let Next::Transfer(options, context) = next else {
        panic!("expected a transfer, got {next:?}");
    };
    assert_eq!(options.url, "http://93.184.216.35/override");
    assert_eq!(options.user_agent, "MyPlayer/1.0");
    assert_eq!(
        options.relative_path,
        format!("{}/00000000-0000-4000-8000-000000920001.mkv", row.playlist_id)
    );
    assert_eq!((options.timeout, options.max_redirects), (3600, 5));
    assert_eq!((context.file_id, context.exceptions), (row.id, 0));
    assert_eq!(context.lock_key, "cached-content-download:playlist:920001");
    assert_eq!(row.status().await?.0, "downloading");
    // The playlist's lock stays held until the transfer ends
    assert!(CacheLock::try_acquire(&row.lock_key(), 10).await.is_none());
    row.reset().await;
    Ok(())
}

#[laravel::test]
async fn waits_while_another_download_of_the_playlist_holds_its_lock(_app: Application) -> laravel::Result<()> {
    let row = Row::new(920_002, Values::new(), Values::new()).await?;
    let _held = CacheLock::try_acquire(&row.lock_key(), 60).await;
    let attempt = Attempt {
        cached_content_file_id: row.id,
        exceptions: 1,
        give_up_at: Some(app_time::instant().as_second() + 3600),
    };

    let next = attempt.run(&[], &app_time::timezone(None)).await?;

    assert!(
        matches!(next, Next::Retry(ref again, 120) if *again == attempt),
        "{next:?}"
    );
    assert_eq!(row.status().await?.0, "pending");
    row.reset().await;
    Ok(())
}

#[laravel::test]
async fn queues_the_wait_on_the_cache_queue(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let row = Row::new(920_003, Values::new(), Values::new()).await?;
    let _held = CacheLock::try_acquire(&row.lock_key(), 60).await;

    DownloadCachedContentFile {
        cached_content_file_id: row.id,
        exceptions: 0,
        give_up_at: Some(app_time::instant().as_second() + 3600),
    }
    .dispatch_sync()
    .await?;

    // The wait, as the job queued it (a job run inline pushes on the sync connection, which
    // drops delays, so the delay is checked on the attempt queued directly)
    assert_eq!(queue.pushed::<DownloadCachedContentFile>().len(), 1);
    DownloadCachedContentFile::queue(Attempt::first(row.id), 120).await?;
    let pushed = queue.pushed::<DownloadCachedContentFile>();
    assert_eq!(pushed[1].delay().as_secs(), 120);
    assert!(pushed[1].queue().ends_with("-cache"));
    row.reset().await;
    Ok(())
}

#[laravel::test]
async fn gives_up_past_the_day(_app: Application) -> laravel::Result<()> {
    let row = Row::new(920_004, Values::new(), Values::new()).await?;
    let attempt = Attempt {
        cached_content_file_id: row.id,
        exceptions: 0,
        give_up_at: Some(app_time::instant().as_second() - 1),
    };

    let next = attempt.run(&[], &app_time::timezone(None)).await?;

    assert!(matches!(next, Next::Stop));
    assert_eq!(
        row.status().await?,
        ("failed".into(), Some("Gave up after a day of attempts.".into()), 1)
    );
    Ok(())
}

#[laravel::test]
async fn fails_a_row_whose_movie_is_gone(_app: Application) -> laravel::Result<()> {
    let row = Row::new(920_005, Values::new(), Values::new()).await?;
    db::table("channels")
        .filter(col("playlist_id").eq(row.playlist_id))
        .delete()
        .await?;

    Attempt::first(row.id).run(&[], &app_time::timezone(None)).await?;

    assert_eq!(
        row.status().await?.1.as_deref(),
        Some("The source channel or episode no longer exists.")
    );
    // Nothing was handed off, so the lock is free
    assert!(CacheLock::try_acquire(&row.lock_key(), 10).await.is_some());
    row.reset().await;
    Ok(())
}

#[laravel::test]
async fn refuses_a_private_source(_app: Application) -> laravel::Result<()> {
    let row = Row::new(
        920_006,
        Values::new().set("url_custom", "http://10.0.0.1/movie.mp4"),
        Values::new(),
    )
    .await?;

    let next = Attempt::first(row.id).run(&[], &app_time::timezone(None)).await?;

    assert!(matches!(next, Next::Stop));
    let (status, message, _) = row.status().await?;
    assert_eq!(status, "failed");
    assert!(
        message
            .unwrap()
            .starts_with("Source URL rejected (private network guard): ")
    );
    row.reset().await;
    Ok(())
}

#[laravel::test]
async fn reclaims_a_download_whose_worker_went_quiet(_app: Application) -> laravel::Result<()> {
    let row = Row::new(920_007, Values::new(), Values::new()).await?;
    let quiet = app_time::to_second(app_time::now(&app_time::timezone(None)));
    let quiet = laravel::time::Timestamp::from_second(quiet.as_second() - 700).unwrap();
    row.set(Values::new().set("status", "downloading").set("updated_at", quiet))
        .await?;

    let next = Attempt::first(row.id).run(&[], &app_time::timezone(None)).await?;

    assert!(matches!(next, Next::Transfer(..)), "{next:?}");
    row.reset().await;
    Ok(())
}

#[laravel::test]
async fn leaves_a_row_another_worker_is_downloading(_app: Application) -> laravel::Result<()> {
    let row = Row::new(920_008, Values::new(), Values::new()).await?;
    row.set(Values::new().set("status", "downloading").set(
        "updated_at",
        app_time::to_second(app_time::now(&app_time::timezone(None))),
    ))
    .await?;

    let next = Attempt::first(row.id).run(&[], &app_time::timezone(None)).await?;

    assert!(matches!(next, Next::Stop));
    assert!(CacheLock::try_acquire(&row.lock_key(), 10).await.is_some());
    row.reset().await;
    Ok(())
}

#[laravel::test]
async fn releases_the_lock_once_the_transfer_completed(_app: Application) -> laravel::Result<()> {
    let row = Row::new(920_009, Values::new(), Values::new()).await?;
    let context = row.holding(0).await;

    let next = attempts::transferred(
        &context,
        &Ok(Outcome {
            status: "completed".into(),
            message: None,
            retry: false,
        }),
        &app_time::timezone(None),
    )
    .await?;

    assert!(next.is_none());
    assert!(CacheLock::try_acquire(&row.lock_key(), 10).await.is_some());
    row.reset().await;
    Ok(())
}

#[laravel::test]
async fn clears_the_flag_of_a_cancelled_transfer(_app: Application) -> laravel::Result<()> {
    let row = Row::new(920_010, Values::new(), Values::new()).await?;
    let flag = format!("cached-content:cancel:{}", row.id);
    php_cache::put(&flag, &serde_json::json!(true), 3600).await;
    let context = row.holding(0).await;

    attempts::transferred(
        &context,
        &Ok(Outcome {
            status: "cancelled".into(),
            message: Some("Cancelled mid-download.".into()),
            retry: false,
        }),
        &app_time::timezone(None),
    )
    .await?;

    assert!(!php_cache::has(&flag).await);
    row.reset().await;
    Ok(())
}

#[laravel::test]
async fn tries_a_failure_again_after_its_backoff(_app: Application) -> laravel::Result<()> {
    let row = Row::new(920_011, Values::new(), Values::new()).await?;
    let timezone = app_time::timezone(None);

    let next = attempts::transferred(&row.holding(1).await, &failed("HTTP error: 503", true), &timezone).await?;
    let (attempt, delay) = next.expect("another attempt");
    assert_eq!((attempt.exceptions, delay), (2, 60));

    // A final failure isn't tried again, and the third retryable one gives up
    assert!(
        attempts::transferred(
            &row.holding(0).await,
            &failed("The provider returned an empty file.", false),
            &timezone
        )
        .await?
        .is_none()
    );
    row.set(Values::new().set("status", "failed")).await?;
    assert!(
        attempts::transferred(&row.holding(2).await, &failed("HTTP error: boom", true), &timezone)
            .await?
            .is_none()
    );
    assert_eq!(row.status().await?.0, "failed");
    row.reset().await;
    Ok(())
}

#[laravel::test]
async fn fails_and_retries_a_transfer_that_broke(_app: Application) -> laravel::Result<()> {
    let row = Row::new(920_012, Values::new(), Values::new()).await?;
    row.set(Values::new().set("status", "downloading")).await?;

    let next = attempts::transferred(
        &row.holding(0).await,
        &Err(laravel::Error::msg("connection reset")),
        &app_time::timezone(None),
    )
    .await?;

    assert_eq!(
        row.status().await?,
        ("failed".into(), Some("Unexpected error: connection reset".into()), 1)
    );
    let (attempt, delay) = next.expect("another attempt");
    assert_eq!((attempt.exceptions, delay), (1, 10));
    row.reset().await;
    Ok(())
}
