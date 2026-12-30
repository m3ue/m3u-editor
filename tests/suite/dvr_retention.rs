//! What the hourly retention keeps of a DVR's recordings: the newest of each series, those young
//! enough, and as many as fit the disk quota, without taking a disk that isn't mounted for one
//! whose files were deleted.

use std::collections::HashMap;
use std::path::PathBuf;

use app::dvr::retention::Options;
use app::jobs::EnforceDvrRetention;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use serde_json::Value;

const GB: u64 = 1024 * 1024 * 1024;

fn now() -> Timestamp {
    "2026-12-20T12:00:00Z".parse().expect("a time")
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

/// A DVR whose disk is a folder of its own, removed with it.
struct Dvr {
    root: PathBuf,
    user: i64,
    setting: i64,
}

impl Drop for Dvr {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Dvr {
    async fn new(setting: Values) -> laravel::Result<Self> {
        let root = std::env::temp_dir().join(format!("dvr-retention-{}", laravel::str::uuid()));
        std::fs::create_dir_all(&root)?;
        let user = insert(
            "users",
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.com")
                .set("password", "unused"),
        )
        .await?;
        let setting = insert("dvr_settings", setting.set("user_id", user).set("enabled", true)).await?;
        Ok(Self { root, user, setting })
    }

    async fn rule(&self, values: Values) -> laravel::Result<i64> {
        insert(
            "dvr_recording_rules",
            values
                .set("user_id", self.user)
                .set("dvr_setting_id", self.setting)
                .set("type", "series"),
        )
        .await
    }

    /// A completed recording that ended days ago, in a file of its title.
    async fn recording(
        &self,
        title: &str,
        days: i64,
        bytes: u64,
        set: impl FnOnce(Values) -> Values,
    ) -> laravel::Result<i64> {
        self.file(title, bytes)?;
        let end = now() - (days * 24).hours();
        let recording = Values::new()
            .set("uuid", laravel::str::uuid())
            .set("user_id", self.user)
            .set("dvr_setting_id", self.setting)
            .set("status", "completed")
            .set("title", title)
            .set("scheduled_start", end - 1.hour())
            .set("scheduled_end", end)
            .set("actual_end", end)
            .set("file_path", format!("{title}.ts"));
        insert("dvr_recordings", set(recording)).await
    }

    /// The recording's file, of so many bytes (none of them written).
    fn file(&self, title: &str, bytes: u64) -> laravel::Result<()> {
        std::fs::File::create(self.path(title))?.set_len(bytes)?;
        Ok(())
    }

    fn path(&self, title: &str) -> PathBuf {
        self.root.join(format!("{title}.ts"))
    }

    async fn enforce(&self, at: Timestamp) -> laravel::Result<()> {
        EnforceDvrRetention {
            options: Options {
                default_disk: "dvr".into(),
                disks: HashMap::from([("dvr".to_owned(), self.root.clone())]),
                now: Some(at.to_string()),
            },
            timezone: None,
            context: Value::Null,
        }
        .dispatch_sync()
        .await
    }

    /// The completed recordings' titles, each with its file still there, and no other file.
    async fn kept(&self) -> laravel::Result<Vec<String>> {
        let kept: Vec<String> = db::table("dvr_recordings")
            .filter(col("status").eq("completed"))
            .order_by(col("title").asc())
            .pluck("title")
            .await?;
        let mut files: Vec<String> = std::fs::read_dir(&self.root)?
            .map(|file| {
                Ok(file?
                    .path()
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned())
            })
            .collect::<std::io::Result<_>>()?;
        files.sort();
        assert_eq!(files, kept, "the files left are the kept recordings'");
        Ok(kept)
    }
}

#[laravel::test]
async fn keeps_the_newest_of_each_series(_app: Application) -> laravel::Result<()> {
    let dvr = Dvr::new(Values::new()).await?;
    let series = |key: &str| Values::new().set("series_key", key);
    // The most generous of a series' rules, and an unlimited one keeps them all
    dvr.rule(series("show").set("keep_last", 1)).await?;
    dvr.rule(series("show").set("keep_last", 2)).await?;
    dvr.rule(series("news").set("keep_last", 1)).await?;
    dvr.rule(series("news")).await?;
    let own = dvr.rule(Values::new().set("keep_last", 1)).await?;
    for (title, days) in [("show-1", 9), ("show-2", 6), ("show-3", 3)] {
        dvr.recording(title, days, 1, |row| row.set("series_key", "show"))
            .await?;
    }
    for (title, days) in [("news-1", 9), ("news-2", 6)] {
        dvr.recording(title, days, 1, |row| row.set("series_key", "news"))
            .await?;
    }
    for (title, days) in [("own-1", 9), ("own-2", 6)] {
        dvr.recording(title, days, 1, |row| row.set("dvr_recording_rule_id", own))
            .await?;
    }
    // A completed recording without a file is no recording
    dvr.recording("ghost", 1, 1, |row| row.set("file_path", None::<String>))
        .await?;
    std::fs::remove_file(dvr.path("ghost"))?;

    dvr.enforce(now()).await?;
    assert_eq!(dvr.kept().await?, ["news-1", "news-2", "own-2", "show-2", "show-3"]);
    // What's gone stays known, so it isn't recorded again
    let purged: Vec<(String, Option<String>)> = db::table("dvr_recordings")
        .select(["title", "file_path"])
        .filter(col("status").eq("purged"))
        .order_by(col("title").asc())
        .get()
        .await?;
    assert_eq!(purged, [("own-1".to_owned(), None), ("show-1".to_owned(), None)]);
    assert!(
        !db::table("dvr_recordings")
            .filter(col("title").eq("ghost"))
            .exists()
            .await?
    );
    Ok(())
}

#[laravel::test]
async fn drops_what_is_too_old(_app: Application) -> laravel::Result<()> {
    let dvr = Dvr::new(Values::new().set("retention_days", 30)).await?;
    dvr.recording("old", 31, 1, |row| row).await?;
    dvr.recording("young", 29, 1, |row| row).await?;
    // The same file as a recording that stays, which keeps it
    dvr.recording("repeat", 40, 1, |row| row.set("file_path", "young.ts"))
        .await?;
    std::fs::remove_file(dvr.path("repeat"))?;
    dvr.recording("failed", 40, 1, |row| row.set("status", "failed"))
        .await?;

    dvr.enforce(now()).await?;
    std::fs::remove_file(dvr.path("failed"))?;
    assert_eq!(dvr.kept().await?, ["young"]);
    let failed: Option<String> = db::table("dvr_recordings")
        .filter(col("title").eq("failed"))
        .value("status")
        .await?;
    assert_eq!(failed.as_deref(), Some("failed"));
    Ok(())
}

#[laravel::test]
async fn frees_the_oldest_files_over_the_quota(_app: Application) -> laravel::Result<()> {
    let dvr = Dvr::new(Values::new().set("global_disk_quota_gb", 3)).await?;
    for (title, days) in [("a-oldest", 9), ("b-older", 6), ("c-newest", 3)] {
        dvr.recording(title, days, GB, |row| row).await?;
    }
    // One whose age isn't known goes last
    dvr.recording("d-unknown", 99, GB, |row| row.set("actual_end", None::<Timestamp>))
        .await?;

    dvr.enforce(now()).await?;
    assert_eq!(dvr.kept().await?, ["b-older", "c-newest", "d-unknown"]);
    // Within the quota, nothing more goes
    dvr.enforce(now()).await?;
    assert_eq!(dvr.kept().await?.len(), 3);
    Ok(())
}

#[laravel::test]
async fn an_unmounted_disk_is_not_an_empty_one(_app: Application) -> laravel::Result<()> {
    let dvr = Dvr::new(Values::new().set("global_disk_quota_gb", 1)).await?;
    dvr.recording("here", 9, 2 * GB, |row| row).await?;
    dvr.recording("back", 6, 1, |row| row).await?;
    dvr.recording("lost", 3, 1, |row| row).await?;
    std::fs::remove_file(dvr.path("back"))?;
    std::fs::remove_file(dvr.path("lost"))?;
    let missing = || async {
        db::table("dvr_recordings")
            .filter(col("file_missing_since").is_not_null())
            .order_by(col("title").asc())
            .pluck::<String>("title")
            .await
    };
    let status = |title: &'static str| async move {
        db::table("dvr_recordings")
            .filter(col("title").eq(title))
            .value::<String>("status")
            .await
    };

    // Most of the library is missing: its owner hears of it once, and nothing is deleted
    dvr.enforce(now()).await?;
    dvr.enforce(now() + 1.hour()).await?;
    assert_eq!(missing().await?, ["back", "lost"]);
    assert!(dvr.path("here").exists());
    let told: Vec<Value> = db::table("notifications").pluck("data").await?;
    assert_eq!(told.len(), 1);
    assert_eq!(told[0]["title"], "DVR recordings missing from storage");

    // Back, the disk is whole again, and over its quota
    dvr.file("back", 1)?;
    dvr.enforce(now() + 2.hours()).await?;
    assert_eq!(missing().await?, ["lost"]);
    assert!(!dvr.path("here").exists());
    assert_eq!(status("here").await?.as_deref(), Some("purged"));
    assert_eq!(status("lost").await?.as_deref(), Some("completed"));

    // A file still missing a week on, with others there, was deleted
    dvr.enforce(now() + (8 * 24).hours()).await?;
    assert_eq!(status("lost").await?.as_deref(), Some("purged"));
    assert_eq!(dvr.kept().await?, ["back"]);

    // With none there, the disk is still what's missing
    std::fs::remove_file(dvr.path("back"))?;
    dvr.enforce(now() + (9 * 24).hours()).await?;
    dvr.enforce(now() + (30 * 24).hours()).await?;
    assert_eq!(status("back").await?.as_deref(), Some("completed"));
    Ok(())
}
