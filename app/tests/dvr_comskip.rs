//! `ProcessComskipOnRecording` (`dvr.comskip`): commercial detection run again on a finished
//! recording, by the stand-in comskip the test app points at (`tests/support/fake-comskip.sh`),
//! on the real test DVR disk (`target/test-storage/dvr`).

use std::path::PathBuf;

use app::dvr::comskip;
use app::dvr::recording::Setting;
use app::support::storage::disk_root;
use laravel::broadcast;
use laravel::db::{self, Values, col};
use laravel::storage;
use laravel::testing::prelude::*;

struct Fixture {
    user_id: i64,
    setting_id: i64,
    /// This test's own folder on the DVR disk.
    folder: String,
}

impl Fixture {
    async fn new(setting: Values) -> laravel::Result<Self> {
        let user_id: i64 = db::table("users")
            .insert_get_id(
                Values::new()
                    .set("name", "comskip")
                    .set("email", format!("comskip-{}@example.test", laravel::str::uuid()))
                    .set("password", "secret"),
                "id",
            )
            .await?;
        let setting_id = db::table("dvr_settings")
            .insert_get_id(
                setting
                    .set("user_id", user_id)
                    .set("storage_disk", "dvr")
                    .set("enable_comskip", true),
                "id",
            )
            .await?;
        Ok(Self {
            user_id,
            setting_id,
            folder: format!("comskip-tests/{}", laravel::str::uuid()),
        })
    }

    /// A recording with this status and file (written on the disk when `write`).
    async fn recording(&self, status: &str, file: Option<&str>, write: bool) -> laravel::Result<i64> {
        let path = file.map(|file| format!("{}/{file}", self.folder));
        if let (Some(path), true) = (&path, write) {
            storage::disk("dvr")?.put(path, "fake-ts-content").await?;
        }
        db::table("dvr_recordings")
            .insert_get_id(
                Values::new()
                    .set("uuid", laravel::str::uuid())
                    .set("user_id", self.user_id)
                    .set("dvr_setting_id", self.setting_id)
                    .set("title", "Show")
                    .set("subtitle", "Pilot")
                    .set("season", 1)
                    .set("episode", 2)
                    .set("status", status)
                    .set("file_path", path)
                    .set("post_processing_step", "Stale step")
                    .set("scheduled_start", laravel::now().timestamp())
                    .set("scheduled_end", laravel::now().timestamp()),
                "id",
            )
            .await
    }

    fn path(&self, file: &str) -> PathBuf {
        disk_root("dvr").expect("a local disk").join(&self.folder).join(file)
    }

    /// The arguments the stand-in comskip was run with, when it ran.
    fn arguments(&self, file: &str) -> Option<Vec<String>> {
        let arguments = std::fs::read_to_string(self.path(&format!("{file}.args"))).ok()?;
        Some(arguments.lines().map(str::to_string).collect())
    }

    async fn step(&self, recording_id: i64) -> laravel::Result<Option<String>> {
        Ok(db::table("dvr_recordings")
            .filter(col("id").eq(recording_id))
            .value::<Option<String>>("post_processing_step")
            .await?
            .flatten())
    }

    /// The owner's bell, as `(title, body)`.
    async fn bell(&self) -> laravel::Result<Vec<(String, String)>> {
        db::table("notifications")
            .select([
                db::raw!("data::json->>'title'").alias("title"),
                db::raw!("data::json->>'body'").alias("body"),
            ])
            .filter(col("notifiable_id").eq(self.user_id))
            .get()
            .await
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(root) = disk_root("dvr") {
            let _ = std::fs::remove_dir_all(root.join(&self.folder));
        }
    }
}

#[laravel::test]
async fn writes_the_edl_clears_the_step_and_tells_the_owner(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let fixture = Fixture::new(Values::new()).await?;
    let id = fixture.recording("completed", Some("Show - S01E02.ts"), true).await?;

    comskip::reprocess(id).await?;

    assert_eq!(
        std::fs::read_to_string(fixture.path("Show - S01E02.edl"))?,
        "1.00\t120.00\t0\n"
    );
    assert!(comskip::default_ini().ends_with("/config/comskip.default.ini"));
    let video = fixture.path("Show - S01E02.ts");
    assert_eq!(
        fixture.arguments("Show - S01E02.ts"),
        Some(vec![
            format!("--ini={}", comskip::default_ini()),
            format!("--output={}", video.parent().expect("a folder").display()),
            video.display().to_string(),
        ])
    );
    assert_eq!(fixture.step(id).await?, None);
    assert_eq!(
        fixture.bell().await?,
        vec![("Comskip reprocessing complete".into(), "Show S01E02 - Pilot".into())]
    );
    Ok(())
}

#[laravel::test]
async fn runs_with_the_settings_own_ini_when_it_is_on_the_disk(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let probe = Fixture::new(Values::new()).await?;
    let ini = format!("{}/custom.ini", probe.folder);
    storage::disk("dvr")?.put(&ini, "[settings]").await?;
    let fixture = Fixture::new(Values::new().set("comskip_ini_path", ini.as_str())).await?;
    let missing = Fixture::new(Values::new().set("comskip_ini_path", "nowhere/custom.ini")).await?;
    let id = fixture.recording("completed", Some("Show.ts"), true).await?;

    comskip::reprocess(id).await?;

    let arguments = fixture.arguments("Show.ts").expect("comskip ran");
    assert_eq!(arguments[0], format!("--ini={}", probe.path("custom.ini").display()));
    let setting = Setting::find(missing.setting_id).await?.expect("the setting");
    assert_eq!(comskip::ini_path(&setting).await, comskip::default_ini());
    Ok(())
}

#[laravel::test]
async fn survives_a_failing_or_slow_comskip(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let fixture = Fixture::new(Values::new()).await?;
    let failing = fixture.recording("completed", Some("fail.ts"), true).await?;
    let slow = fixture.recording("completed", Some("slow.ts"), true).await?;
    let clean = fixture.recording("completed", Some("clean.ts"), true).await?;

    for id in [failing, slow, clean] {
        comskip::reprocess(id).await?;
        assert_eq!(fixture.step(id).await?, None);
    }

    for file in ["fail.edl", "slow.edl", "clean.edl"] {
        assert!(!fixture.path(file).exists(), "{file}");
    }
    assert_eq!(fixture.bell().await?.len(), 3);
    Ok(())
}

#[laravel::test]
async fn leaves_a_recording_without_its_file_alone(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let fixture = Fixture::new(Values::new()).await?;
    let no_path = fixture.recording("completed", None, false).await?;
    let not_completed = fixture.recording("recording", Some("live.ts"), true).await?;
    let gone = fixture.recording("completed", Some("gone.ts"), false).await?;

    for id in [no_path, not_completed, gone] {
        comskip::reprocess(id).await?;
        // Skipped before the step is set or cleared
        assert_eq!(fixture.step(id).await?.as_deref(), Some("Stale step"));
    }
    comskip::reprocess(i64::MAX).await?;

    assert_eq!(fixture.arguments("live.ts"), None);
    // Each found recording's owner still hears the reprocessing finished, as in PHP
    assert_eq!(fixture.bell().await?.len(), 3);
    Ok(())
}

#[laravel::test]
async fn tells_the_owner_when_the_retries_run_out(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let fixture = Fixture::new(Values::new()).await?;
    let id = fixture.recording("completed", Some("Show.ts"), true).await?;

    comskip::reprocess_failed(id, &laravel::Error::msg("worker lost")).await?;

    assert_eq!(
        fixture.bell().await?,
        vec![("Comskip reprocessing failed".into(), "Show S01E02 - Pilot".into())]
    );
    Ok(())
}
