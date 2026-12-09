//! `PostProcessDvrRecording` (`dvr.post_process`): a finished capture downloaded from the
//! proxy (faked), joined by the stand-in ffmpeg (`tests/support/fake-ffmpeg.sh`) on the real
//! test DVR disk (`target/test-storage/dvr`), filed under a name of its own, and completed.

use std::path::PathBuf;
use std::time::Duration;

use app::dvr::actions::{self, Clock, Target};
use app::dvr::hls::ManifestPolling;
use app::dvr::post_process::{self, Handled};
use app::dvr::recording::{self, Recording, Setting};
use app::jobs::{GenerateDvrNfo, PostProcessDvrRecording, StopDvrRecording};
use app::support::callbacks;
use app::support::settings::GeneralSettings;
use app::support::storage::disk_root;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel::{broadcast, queue};
use serde_json::json;

const NO_WAIT: ManifestPolling = ManifestPolling {
    attempts: 3,
    delay: Duration::ZERO,
};

const MANIFEST: &str = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:6\n#EXTINF:5.0,\nlive000000.ts\n#EXTINF:5.4,\nlive000001.ts\n#EXT-X-ENDLIST\n";

fn at(time: &str) -> Timestamp {
    format!("2026-11-03T{time}:00Z").parse().expect("a timestamp")
}

struct Fixture {
    user_id: i64,
    playlist_id: i64,
    setting_id: i64,
    /// This test's own title, so its library folder is its own.
    title: String,
}

impl Fixture {
    async fn new(setting: Values) -> laravel::Result<Self> {
        let user_id: i64 = db::table("users")
            .insert_get_id(
                Values::new()
                    .set("name", "dvr")
                    .set("email", format!("dvr-{}@example.test", laravel::str::uuid()))
                    .set("password", "secret"),
                "id",
            )
            .await?;
        let playlist_id: i64 = db::table("playlists")
            .insert_get_id(
                Values::new()
                    .set("name", "TV")
                    .set("uuid", laravel::str::uuid().to_string())
                    .set("user_id", user_id),
                "id",
            )
            .await?;
        let setting_id = db::table("dvr_settings")
            .insert_get_id(
                setting
                    .set("user_id", user_id)
                    .set("playlist_id", playlist_id)
                    .set("storage_disk", "dvr"),
                "id",
            )
            .await?;
        Ok(Self {
            user_id,
            playlist_id,
            setting_id,
            title: format!("Match {}", laravel::str::uuid()),
        })
    }

    /// A post-processing recording of this fixture's programme.
    async fn recording(&self, start: &str, values: impl FnOnce(Values) -> Values) -> laravel::Result<i64> {
        self.recording_in("post_processing", start, values).await
    }

    /// A recording of this fixture's programme with this status.
    async fn recording_in(
        &self,
        status: &str,
        start: &str,
        values: impl FnOnce(Values) -> Values,
    ) -> laravel::Result<i64> {
        db::table("dvr_recordings")
            .insert_get_id(
                values(
                    Values::new()
                        .set("uuid", laravel::str::uuid())
                        .set("user_id", self.user_id)
                        .set("dvr_setting_id", self.setting_id)
                        .set("title", self.title.as_str())
                        .set("status", status)
                        .set("scheduled_start", at(start))
                        .set("scheduled_end", at("23:59"))
                        .set("programme_start", at(start)),
                ),
                "id",
            )
            .await
    }

    /// A rule of this type for the fixture's setting.
    async fn rule(&self, kind: &str) -> laravel::Result<i64> {
        db::table("dvr_recording_rules")
            .insert_get_id(
                Values::new()
                    .set("user_id", self.user_id)
                    .set("dvr_setting_id", self.setting_id)
                    .set("type", kind),
                "id",
            )
            .await
    }

    /// The library path `name` takes in this fixture's folder.
    fn library(&self, name: &str) -> String {
        format!("library/2026/{}/{} - {name}", self.title, self.title)
    }

    fn path(&self, relative: &str) -> PathBuf {
        disk_root("dvr").expect("a local disk").join(relative)
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("the folder");
        std::fs::write(path, contents).expect("the file");
    }

    /// A capture already on the disk under `live/<uuid>`, as the proxy-less path finds it.
    async fn capture(&self, recording_id: i64, segments: &[(&str, &str)]) -> laravel::Result<()> {
        let uuid = self.row(recording_id).await?.uuid;
        let mut manifest = String::from("#EXTM3U\n");
        for (name, contents) in segments {
            manifest += &format!("#EXTINF:2.0,\n{name}\n");
            self.write(&format!("live/{uuid}/{name}"), contents);
        }
        self.write(&format!("live/{uuid}/live.m3u8"), &manifest);
        Ok(())
    }

    async fn row(&self, recording_id: i64) -> laravel::Result<Recording> {
        Ok(Recording::find(recording_id).await?.expect("the recording"))
    }

    async fn column(&self, recording_id: i64, column: &str) -> laravel::Result<Option<String>> {
        Ok(db::table("dvr_recordings")
            .filter(col("id").eq(recording_id))
            .value::<Option<String>>(column)
            .await?
            .flatten())
    }

    async fn setting(&self) -> laravel::Result<Setting> {
        Ok(Setting::find(self.setting_id).await?.expect("the setting"))
    }

    /// The owner's bell, as `(title, body)`.
    async fn bell(&self) -> laravel::Result<Vec<(String, String)>> {
        db::table("notifications")
            .select([
                db::raw!("data::json->>'title'").alias("title"),
                db::raw!("data::json->>'body'").alias("body"),
            ])
            .filter(col("notifiable_id").eq(self.user_id))
            .order_by(col("created_at").asc())
            .get()
            .await
    }

    /// The playlist's TV notifications, as `(title, status, admin_only)`.
    async fn tv(&self) -> laravel::Result<Vec<(String, String, bool)>> {
        db::table("tv_notifications")
            .select(["title", "status", "admin_only"])
            .filter(col("notifiable_type").eq("playlist") & col("notifiable_id").eq(self.playlist_id))
            .get()
            .await
    }

    /// The files under this fixture's library folder.
    fn library_files(&self) -> Vec<String> {
        let folder = self.path(&format!("library/2026/{}", self.title));
        let mut files: Vec<String> = std::fs::read_dir(folder)
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                    .filter(|name| !name.ends_with(".args"))
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        files
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(root) = disk_root("dvr") {
            let _ = std::fs::remove_dir_all(root.join("library/2026").join(&self.title));
        }
    }
}

async fn run(recording_id: i64) -> laravel::Result<Handled> {
    post_process::handle(recording_id, NO_WAIT).await
}

#[laravel::test]
async fn completes_recordings_into_files_of_their_own(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let queue = queue::fake();
    let callbacks = callbacks::fake();

    // Downloaded from the proxy, joined as MPEG-TS, NFOs and the library queued
    let http = client::fake()
        .with("/broadcast/net-abc/live.m3u8", MANIFEST)
        .with("/broadcast/net-abc/segment/live000000.ts", "SEG0")
        .with("/broadcast/net-abc/segment/live000001.ts", "SEG1")
        .with("/broadcast/net-abc", 200)
        .prevent_stray_requests();
    let fixture = Fixture::new(
        Values::new()
            .set("dvr_output_format", "ts")
            .set("enable_metadata_enrichment", false)
            .set("generate_nfo_files", true),
    )
    .await?;
    let rule = fixture.rule("once").await?;
    let downloaded = fixture
        .recording("15:00", |values| {
            values
                .set("proxy_network_id", "net-abc")
                .set("dvr_recording_rule_id", rule)
                .set("season", 2)
                .set("episode", 5)
        })
        .await?;
    let uuid = fixture.row(downloaded).await?.uuid;

    assert_eq!(run(downloaded).await?, Handled::Done);

    let recording = fixture.row(downloaded).await?;
    let path = fixture.library("S02E05.ts");
    assert_eq!(recording.status, "completed");
    assert_eq!(recording.file_path.as_deref(), Some(path.as_str()));
    assert_eq!(std::fs::read_to_string(fixture.path(&path))?, "SEG0SEG1");
    assert_eq!(recording.file_size_bytes, Some(8));
    assert_eq!(recording.duration_seconds, Some(10));
    assert_eq!(recording.proxy_network_id, None);
    assert_eq!(fixture.column(downloaded, "post_processing_step").await?, None);
    assert!(!fixture.path(&format!("live/{uuid}")).exists());
    http.assert_sent(|request| request.method() == "DELETE" && request.url().ends_with("/broadcast/net-abc"));
    assert!(
        !db::table("dvr_recording_rules")
            .filter(col("id").eq(rule))
            .exists()
            .await?
    );
    assert_eq!(
        queue
            .pushed::<GenerateDvrNfo>()
            .iter()
            .map(|job| job.job().recording_id)
            .collect::<Vec<_>>(),
        vec![downloaded]
    );
    assert_eq!(
        callbacks.take(),
        vec![(
            "App\\Jobs\\RustWorker\\DvrRecordingJobRequested@handle".to_string(),
            json!({ "job": "integrate", "recording_id": downloaded })
        )]
    );
    assert_eq!(
        fixture.bell().await?,
        vec![("Recording Complete".into(), fixture.title.clone())]
    );
    assert_eq!(
        fixture.tv().await?,
        vec![("Recording Complete".into(), "success".into(), true)]
    );

    // Two same-day captures already on the disk, joined by ffmpeg into numbered MKVs, then
    // enriched
    let fixture = Fixture::new(Values::new().set("dvr_output_format", "mkv")).await?;
    let afternoon = fixture.recording("15:00", |values| values).await?;
    let evening = fixture.recording("20:00", |values| values).await?;
    fixture.capture(afternoon, &[("a0.ts", "A0"), ("a1.ts", "A1")]).await?;
    fixture.capture(evening, &[("e0.ts", "E0")]).await?;

    run(afternoon).await?;
    run(evening).await?;

    let first = fixture.library("2026-11-03.mkv");
    let second = fixture.library("2026-11-03 (2).mkv");
    assert_eq!(fixture.row(afternoon).await?.file_path.as_deref(), Some(first.as_str()));
    assert_eq!(fixture.row(evening).await?.file_path.as_deref(), Some(second.as_str()));
    assert_eq!(std::fs::read_to_string(fixture.path(&first))?, "A0A1");
    assert_eq!(std::fs::read_to_string(fixture.path(&second))?, "E0");
    assert_eq!(fixture.row(evening).await?.duration_seconds, Some(2));
    let arguments = std::fs::read_to_string(fixture.path(&format!("{first}.args")))?;
    let arguments: Vec<&str> = arguments.lines().collect();
    assert_eq!(arguments[..6], ["-y", "-f", "concat", "-safe", "0", "-i"]);
    assert_eq!(arguments[7..11], ["-c", "copy", "-f", "matroska"]);
    assert_eq!(
        callbacks.take(),
        [afternoon, evening]
            .map(|id| (
                "App\\Jobs\\RustWorker\\DvrRecordingJobRequested@handle".to_string(),
                json!({ "job": "enrich", "recording_id": id })
            ))
            .to_vec()
    );

    // A re-run under a new name removes the previous output, unless another recording uses it
    let fixture = Fixture::new(Values::new().set("dvr_output_format", "mkv")).await?;
    let old = fixture.library("2026-11-03.mp4");
    fixture.write(&old, "old");
    let shared = fixture.library("2026-11-03 (shared).mp4");
    fixture.write(&shared, "shared");
    let rerun = fixture
        .recording("15:00", |values| values.set("file_path", old.as_str()))
        .await?;
    let sharing = fixture
        .recording("16:00", |values| values.set("file_path", shared.as_str()))
        .await?;
    fixture
        .recording_in("completed", "17:00", |values| values.set("file_path", shared.as_str()))
        .await?;
    fixture.capture(rerun, &[("r.ts", "R")]).await?;
    fixture.capture(sharing, &[("s.ts", "S")]).await?;

    run(rerun).await?;
    run(sharing).await?;

    assert_eq!(
        fixture.library_files(),
        vec![
            format!("{} - 2026-11-03 (2).mkv", fixture.title),
            format!("{} - 2026-11-03 (shared).mp4", fixture.title),
            format!("{} - 2026-11-03.mkv", fixture.title),
        ]
    );
    callbacks.take();

    // Joined from the proxy's in-progress manifest when the final one is missing
    let fixture = Fixture::new(Values::new().set("dvr_output_format", "ts")).await?;
    let id = fixture.recording("15:00", |values| values).await?;
    let uuid = fixture.row(id).await?.uuid;
    fixture.write(&format!("live/{uuid}/live.m3u8.tmp"), "#EXTM3U\n#EXTINF:3.0,\nx.ts\n");
    fixture.write(&format!("live/{uuid}/x.ts"), "X");

    run(id).await?;

    let path = fixture.library("2026-11-03.ts");
    assert_eq!(std::fs::read_to_string(fixture.path(&path))?, "X");
    assert_eq!(fixture.row(id).await?.duration_seconds, Some(3));
    assert_eq!(fixture.row(id).await?.status, "completed");
    callbacks.take();

    // Comskip marks the file when the setting runs it, unless the recording's rule says not to
    let fixture = Fixture::new(Values::new().set("dvr_output_format", "ts").set("enable_comskip", true)).await?;
    let opted_out = db::table("dvr_recording_rules")
        .insert_get_id(
            Values::new()
                .set("user_id", fixture.user_id)
                .set("dvr_setting_id", fixture.setting_id)
                .set("type", "series")
                .set("enable_comskip", false),
            "id",
        )
        .await?;
    let marked = fixture
        .recording("15:00", |values| values.set("season", 1).set("episode", 1))
        .await?;
    let unmarked = fixture
        .recording("15:00", |values| {
            values
                .set("season", 1)
                .set("episode", 2)
                .set("dvr_recording_rule_id", opted_out)
        })
        .await?;
    fixture.capture(marked, &[("m.ts", "M")]).await?;
    fixture.capture(unmarked, &[("u.ts", "U")]).await?;

    run(marked).await?;
    run(unmarked).await?;

    assert_eq!(
        std::fs::read_to_string(fixture.path(&fixture.library("S01E01.edl")))?,
        "1.00\t120.00\t0\n"
    );
    assert!(!fixture.path(&fixture.library("S01E02.edl")).exists());
    assert_eq!(fixture.row(unmarked).await?.status, "completed");
    callbacks.take();
    Ok(())
}

#[laravel::test]
async fn fails_a_recording_whose_capture_cannot_be_had(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _queue = queue::fake();
    let _http = client::fake()
        .with("/broadcast/gone/*", 404)
        .with("/broadcast/empty/live.m3u8", "#EXTM3U\n#EXT-X-ENDLIST\n")
        .with("/broadcast/partial/live.m3u8", MANIFEST)
        .with("/broadcast/partial/segment/live000000.ts", "SEG0")
        .with("/broadcast/partial/segment/live000001.ts", 404)
        .prevent_stray_requests();
    let fixture = Fixture::new(Values::new()).await?;
    let rule = fixture.rule("manual").await?;
    let gone = fixture
        .recording("15:00", |values| {
            values
                .set("proxy_network_id", "gone")
                .set("dvr_recording_rule_id", rule)
        })
        .await?;
    let empty = fixture
        .recording("16:00", |values| values.set("proxy_network_id", "empty"))
        .await?;
    let partial = fixture
        .recording("17:00", |values| values.set("proxy_network_id", "partial"))
        .await?;
    let local = fixture.recording("18:00", |values| values).await?;

    for id in [gone, empty, partial, local] {
        run(id).await?;
        assert_eq!(fixture.row(id).await?.status, "failed");
        assert_eq!(fixture.column(id, "post_processing_step").await?, None);
    }

    let uuid = fixture.row(local).await?.uuid;
    let errors = [
        "HLS download failed: HLS manifest for broadcast gone could not be fetched after retries".to_string(),
        "HLS download failed: HLS manifest for broadcast empty contained no segments".to_string(),
        "HLS download failed: Failed to download segment live000001.ts from proxy: HTTP 404".to_string(),
        format!(
            "HLS manifest not found at {}",
            fixture.path(&format!("live/{uuid}/live.m3u8")).display()
        ),
    ];
    for (id, error) in [gone, empty, partial, local].into_iter().zip(errors) {
        assert_eq!(fixture.column(id, "error_message").await?, Some(error));
    }
    // A failed recording's spent manual rule goes, as the model's `updated` hook does
    assert!(
        !db::table("dvr_recording_rules")
            .filter(col("id").eq(rule))
            .exists()
            .await?
    );
    assert_eq!(fixture.bell().await?.len(), 4);
    assert!(
        fixture
            .bell()
            .await?
            .iter()
            .all(|(title, _)| title == "Recording Failed")
    );
    assert_eq!(
        fixture.tv().await?[0],
        ("Recording Failed".into(), "danger".into(), true)
    );
    Ok(())
}

#[laravel::test]
async fn fails_a_join_missing_a_segment(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _queue = queue::fake();
    let fixture = Fixture::new(Values::new().set("dvr_output_format", "ts")).await?;
    let broken = fixture.recording("16:00", |values| values).await?;
    let uuid = fixture.row(broken).await?.uuid;
    fixture.write(&format!("live/{uuid}/live.m3u8"), "#EXTM3U\n#EXTINF:3.0,\nmissing.ts\n");

    run(broken).await?;

    let error = fixture.column(broken, "error_message").await?.expect("an error");
    assert!(error.starts_with("HLS concat failed: Segment not found: "), "{error}");
    assert!(error.ends_with(&format!("live/{uuid}/missing.ts")), "{error}");
    assert_eq!(fixture.row(broken).await?.file_path, None);
    assert!(fixture.library_files().is_empty());
    Ok(())
}

#[laravel::test]
async fn gives_back_the_name_a_failed_join_claimed(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _queue = queue::fake();
    let fixture = Fixture::new(Values::new().set("dvr_output_format", "mkv")).await?;
    let fresh = fixture.recording("15:00", |values| values).await?;
    fixture.capture(fresh, &[("broken.ts", "not video")]).await?;
    // A re-run in a new format that fails keeps the previous file and its pointer
    let old = fixture.library("2026-11-03.mp4");
    fixture.write(&old, "original video");
    let rerun = fixture
        .recording("20:00", |values| values.set("file_path", old.as_str()))
        .await?;
    fixture.capture(rerun, &[("broken.ts", "not video")]).await?;

    run(fresh).await?;
    run(rerun).await?;

    assert_eq!(fixture.row(fresh).await?.status, "failed");
    assert_eq!(fixture.row(fresh).await?.file_path, None);
    assert_eq!(fixture.row(rerun).await?.file_path.as_deref(), Some(old.as_str()));
    assert_eq!(std::fs::read_to_string(fixture.path(&old))?, "original video");
    assert_eq!(
        fixture.library_files(),
        vec![format!("{} - 2026-11-03.mp4", fixture.title)]
    );
    let error = fixture.column(fresh, "error_message").await?.expect("an error");
    assert!(
        error.starts_with("HLS concat failed: ffmpeg concat exited with code 1: Invalid data found"),
        "{error}"
    );
    Ok(())
}

#[laravel::test]
async fn reserves_a_name_no_other_recording_uses(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(Values::new().set("dvr_output_format", "mkv")).await?;
    let timezone = GeneralSettings::load().await?.timezone();
    let setting = fixture.setting().await?;
    let base = fixture.library("2026-11-03.mkv");
    let reserve = |id: i64| {
        let fixture = &fixture;
        let setting = &setting;
        let timezone = &timezone;
        async move {
            let recording = fixture.row(id).await?;
            post_process::reserve_output_path(&recording, setting, "dvr", timezone)
                .await
                .map_err(laravel::Error::msg)
        }
    };

    // Same-day recordings, and a repeat of an episode, get their own names
    let first = fixture.recording("15:00", |values| values).await?;
    let second = fixture.recording("20:00", |values| values).await?;
    assert_eq!(reserve(first).await?, base);
    assert_eq!(reserve(second).await?, fixture.library("2026-11-03 (2).mkv"));
    assert_eq!(
        fixture.row(second).await?.file_path,
        Some(fixture.library("2026-11-03 (2).mkv"))
    );
    let episode = |values: Values| values.set("season", 2).set("episode", 5);
    let original = fixture.recording("15:00", episode).await?;
    let repeat = fixture.recording("23:00", episode).await?;
    assert_eq!(reserve(original).await?, fixture.library("S02E05.mkv"));
    assert_eq!(reserve(repeat).await?, fixture.library("S02E05 (2).mkv"));

    // A retry reuses its own claim, unless the output format changed since
    assert_eq!(reserve(first).await?, base);
    db::table("dvr_settings")
        .filter(col("id").eq(fixture.setting_id))
        .update(Values::new().set("dvr_output_format", "mp4"))
        .await?;
    let setting = fixture.setting().await?;
    let recording = fixture.row(first).await?;
    assert_eq!(
        post_process::reserve_output_path(&recording, &setting, "dvr", &timezone).await,
        Ok(fixture.library("2026-11-03.mp4"))
    );
    Ok(())
}

#[laravel::test]
async fn never_takes_a_file_on_disk_or_another_rows_name(_app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new(Values::new().set("dvr_output_format", "mkv")).await?;
    let timezone = GeneralSettings::load().await?.timezone();
    let setting = fixture.setting().await?;
    let base = fixture.library("2026-11-03.mkv");

    // A stray file nobody references stays as it is
    fixture.write(&base, "an existing recording nobody references");
    let recording = fixture.row(fixture.recording("15:00", |values| values).await?).await?;
    assert_eq!(
        post_process::reserve_output_path(&recording, &setting, "dvr", &timezone).await,
        Ok(fixture.library("2026-11-03 (2).mkv"))
    );
    assert_eq!(
        std::fs::read_to_string(fixture.path(&base))?,
        "an existing recording nobody references"
    );

    // A name another row points at is skipped even with its file missing, and so is a legacy
    // file this recording shares with another
    let other = fixture.library("2026-11-03 (3).mkv");
    fixture
        .recording_in("completed", "09:00", |values| values.set("file_path", other.as_str()))
        .await?;
    let sharing = fixture
        .row(
            fixture
                .recording("20:00", |values| values.set("file_path", other.as_str()))
                .await?,
        )
        .await?;
    assert_eq!(
        post_process::reserve_output_path(&sharing, &setting, "dvr", &timezone).await,
        Ok(fixture.library("2026-11-03 (4).mkv"))
    );
    Ok(())
}

#[laravel::test]
async fn skips_recordings_it_should_not_process(app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let fixture = Fixture::new(Values::new()).await?;
    let once = fixture.rule("once").await?;
    let manual = fixture.rule("manual").await?;
    let cancelled = fixture
        .recording_in("cancelled", "15:00", |values| values.set("dvr_recording_rule_id", once))
        .await?;
    let cancelled_manual = fixture
        .recording_in("cancelled", "16:00", |values| {
            values.set("dvr_recording_rule_id", manual)
        })
        .await?;
    let recording = fixture.recording_in("recording", "17:00", |values| values).await?;

    for id in [cancelled, cancelled_manual, recording] {
        assert_eq!(run(id).await?, Handled::Done);
    }
    assert_eq!(run(i64::MAX).await?, Handled::Missing);

    // A cancelled recording's one-shot rule goes; its status and the rest stay
    assert!(
        !db::table("dvr_recording_rules")
            .filter(col("id").eq(once))
            .exists()
            .await?
    );
    assert!(
        db::table("dvr_recording_rules")
            .filter(col("id").eq(manual))
            .exists()
            .await?
    );
    assert_eq!(fixture.row(cancelled).await?.status, "cancelled");
    assert_eq!(fixture.row(recording).await?.status, "recording");
    assert!(fixture.bell().await?.is_empty());

    app.job(PostProcessDvrRecording { recording_id: i64::MAX })
        .await
        .assert_failed();
    Ok(())
}

#[laravel::test]
async fn runs_one_attempt_per_recording_at_a_time(app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let fixture = Fixture::new(Values::new()).await?;
    let id = fixture.recording("15:00", |values| values).await?;

    // Another attempt is running: this one is dropped, not released
    let running = post_process::lock(id).await?.expect("the lock");
    app.job(PostProcessDvrRecording { recording_id: id })
        .await
        .assert_succeeded();
    assert_eq!(fixture.row(id).await?.status, "post_processing");
    running.release().await?;

    // Alone, it runs (and fails here, with no capture), then frees the lock
    app.job(PostProcessDvrRecording { recording_id: id })
        .await
        .assert_succeeded();
    assert_eq!(fixture.row(id).await?.status, "failed");
    let lock = post_process::lock(id).await?.expect("the lock is free again");
    lock.release().await?;
    Ok(())
}

#[laravel::test]
async fn queues_the_fallback_post_processing_for_a_cancelled_capture(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let queue = queue::fake();
    let http = client::fake()
        .with("/broadcast/net-cancel/stop", 200)
        .prevent_stray_requests();
    let fixture = Fixture::new(Values::new()).await?;
    let settings = GeneralSettings::load().await?;
    let clock = Clock {
        now: laravel::now().timestamp(),
        timezone: settings.timezone(),
        settings: &settings,
    };
    let with_footage = fixture
        .recording_in("recording", "15:00", |values| {
            values.set("proxy_network_id", "net-cancel")
        })
        .await?;
    let without_footage = fixture.recording_in("scheduled", "16:00", |values| values).await?;

    for id in [with_footage, without_footage] {
        actions::cancel(&clock, &Target::find(id).await?.expect("the recording")).await?;
    }

    http.assert_sent(|request| request.url().ends_with("/broadcast/net-cancel/stop"));
    assert_eq!(fixture.row(with_footage).await?.status, "post_processing");
    assert_eq!(fixture.row(without_footage).await?.status, "cancelled");
    let pushed = queue.pushed::<PostProcessDvrRecording>();
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].job().recording_id, with_footage);
    assert_eq!(pushed[0].delay().as_secs(), 60);
    assert!(pushed[0].queue().ends_with("-dvr"), "{}", pushed[0].queue());
    assert_eq!(
        fixture.tv().await?,
        vec![
            ("Recording Cancelled".into(), "warning".into(), true),
            ("Recording Cancelled".into(), "warning".into(), true),
        ]
    );
    Ok(())
}

#[laravel::test]
async fn notifies_only_the_guest_who_recorded_while_they_may_use_the_dvr(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _queue = queue::fake();
    let fixture = Fixture::new(Values::new()).await?;
    let timezone = GeneralSettings::load().await?.timezone();
    let guest = |name: &str, values: Values| {
        db::table("playlist_auths").insert_get_id(
            values
                .set("name", name.to_owned())
                .set("user_id", fixture.user_id)
                .set("username", format!("{name}-{}", laravel::str::uuid()))
                .set("password", "secret"),
            "id",
        )
    };
    let allowed: i64 = guest("allowed", Values::new().set("enabled", true).set("dvr_enabled", true)).await?;
    let disabled: i64 = guest("disabled", Values::new().set("enabled", false).set("dvr_enabled", true)).await?;
    let no_dvr: i64 = guest("no-dvr", Values::new().set("enabled", true).set("dvr_enabled", false)).await?;
    let expired: i64 = guest(
        "expired",
        Values::new()
            .set("enabled", true)
            .set("dvr_enabled", true)
            .set("expires_at", db::raw!("now() - interval '1 day'")),
    )
    .await?;

    for auth in [allowed, disabled, no_dvr, expired] {
        let id = fixture
            .recording_in("completed", "15:00", |values| values.set("playlist_auth_id", auth))
            .await?;
        recording::notify_tv(id, "Recording Complete", "success", &timezone).await?;
    }

    let notified: Vec<(Option<i64>, bool)> = db::table("tv_notifications")
        .select(["playlist_auth_id", "admin_only"])
        .filter(col("notifiable_type").eq("playlist") & col("notifiable_id").eq(fixture.playlist_id))
        .get()
        .await?;
    assert_eq!(notified, vec![(Some(allowed), false)]);
    Ok(())
}

#[laravel::test]
async fn stops_recordings_into_post_processing(app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let queue = queue::fake();
    let http = client::fake()
        .with("/broadcast/net-stop/stop", 200)
        .prevent_stray_requests();
    let fixture = Fixture::new(Values::new()).await?;
    let recording = fixture
        .recording_in("recording", "15:00", |values| {
            values.set("proxy_network_id", "net-stop")
        })
        .await?;
    let unstarted = fixture.recording_in("scheduled", "16:00", |values| values).await?;
    let cancelled = fixture.recording_in("cancelled", "17:00", |values| values).await?;
    let failed = fixture.recording_in("failed", "18:00", |values| values).await?;

    // Queued once per recording until the queued stop has run
    for id in [recording, recording, unstarted, cancelled, failed] {
        StopDvrRecording::queue(id).await?;
    }
    let pushed = queue.pushed::<StopDvrRecording>();
    assert_eq!(
        pushed.iter().map(|job| job.job().recording_id).collect::<Vec<_>>(),
        vec![recording, unstarted, cancelled, failed]
    );
    assert!(pushed[0].queue().ends_with("-dvr"), "{}", pushed[0].queue());

    for id in [recording, unstarted, cancelled, failed] {
        app.job(StopDvrRecording { recording_id: id }).await.assert_succeeded();
    }

    http.assert_sent_count(1);
    http.assert_sent(|request| request.method() == "POST" && request.url().ends_with("/broadcast/net-stop/stop"));
    let stopped = fixture.row(recording).await?;
    assert_eq!(stopped.status, "post_processing");
    // The broadcast id stays for the download; the proxy's callback stamps the real end
    assert_eq!(stopped.proxy_network_id.as_deref(), Some("net-stop"));
    assert_eq!(stopped.actual_end, None);
    assert_eq!(fixture.row(unstarted).await?.status, "post_processing");
    assert_eq!(fixture.row(cancelled).await?.status, "cancelled");
    assert_eq!(fixture.row(failed).await?.status, "failed");
    let fallbacks = queue.pushed::<PostProcessDvrRecording>();
    assert_eq!(
        fallbacks.iter().map(|job| job.job().recording_id).collect::<Vec<_>>(),
        vec![recording, unstarted]
    );
    assert!(fallbacks.iter().all(|job| job.delay().as_secs() == 60));

    // Once it ran, the recording can be stopped again; a missing one fails the job
    StopDvrRecording::queue(recording).await?;
    assert_eq!(queue.pushed::<StopDvrRecording>().len(), 5);
    app.job(StopDvrRecording {
        recording_id: recording,
    })
    .await
    .assert_succeeded();
    app.job(StopDvrRecording { recording_id: i64::MAX })
        .await
        .assert_failed();
    Ok(())
}
