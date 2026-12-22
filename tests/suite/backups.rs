//! Backup & Restore: the page and its actions, the backup and restore jobs, pruning, and the
//! backup a playlist takes before it syncs. The archives live on the test storage's real
//! `local` disk, which every test here shares, so they take turns.

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use app::backup;
use app::jobs::{BackupBeforePlaylistImport, CreateBackup, ImportPlaylistChunks, RestoreBackup};
use app::models::User;
use app::support::php_cache::CacheLock;
use laravel::db::{self, Values, col};
use laravel::http::client::Attachment;
use laravel::process::{self, Invocation};
use laravel::queue;
use laravel::testing::prelude::*;
use laravel::time::SignedDuration;

/// One test at a time on the shared backup directory, which each starts empty.
async fn backups_directory() -> tokio::sync::MutexGuard<'static, ()> {
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let turn = TURN.lock().await;
    let directory = directory();
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("the backup directory");
    turn
}

fn directory() -> PathBuf {
    app::support::storage::local_disk().join(backup::NAME)
}

/// An archive named for `days_ago` (the date the list reads from its name), holding `files`.
fn archive(days_ago: i64, files: &[(&str, &[u8])]) -> String {
    let at = laravel::now().timestamp() - SignedDuration::from_hours(24 * days_ago);
    let name = at.strftime("%Y-%m-%d-%H-%M-%S.zip").to_string();
    write_zip(&name, files);
    format!("{}/{name}", backup::NAME)
}

fn write_zip(name: &str, files: &[(&str, &[u8])]) {
    let file = std::fs::File::create(directory().join(name)).expect("the archive");
    let mut zip = zip::ZipWriter::new(file);
    for (path, contents) in files {
        zip.start_file(*path, zip::write::SimpleFileOptions::default())
            .expect("an entry");
        zip.write_all(contents).expect("the entry's contents");
    }
    zip.finish().expect("the archive written");
}

fn exists(path: &str) -> bool {
    app::support::storage::local_disk().join(path).exists()
}

async fn user(email: &str, is_admin: bool) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "Backup Tester")
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", is_admin)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn bell(user_id: i64) -> laravel::Result<Vec<(String, String)>> {
    db::table("notifications")
        .select([
            db::raw!("data::json->>'title'").alias("title"),
            db::raw!("data::json->>'body'").alias("body"),
        ])
        .filter(col("notifiable_id").eq(user_id))
        .get()
        .await
}

/// The key a row of `path` has: its disk and base64url path.
fn key(path: &str) -> String {
    let encoded = app::support::hash::base64_encode(path.as_bytes());
    format!(
        "local/{}",
        encoded.replace('+', "-").replace('/', "_").trim_end_matches('=')
    )
}

#[laravel::test]
async fn admins_see_the_backups_newest_first(app: Application) -> laravel::Result<()> {
    let _turn = backups_directory().await;
    let admin = user("admin@example.com", true).await?;
    let member = user("member@example.com", false).await?;
    let older = archive(3, &[("db-dumps/postgresql-m3ue.sql", b"CREATE TABLE t ();")]);
    let newer = archive(1, &[("db-dumps/postgresql-m3ue.sql", b"CREATE TABLE t ();")]);

    app.get("/backups").acting_as(&member).await.assert_forbidden();
    app.get("/backups")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("backups/Index")
        .equals("table.rows.0.cells.path", newer.as_str())
        .equals("table.rows.1.cells.path", older.as_str())
        .equals("table.rows.0.key", key(&newer).as_str())
        .equals("table.header_actions.0.fields.0.input.options.1.value", older.as_str())
        .equals("table.pagination.total", 2);

    // Sorted by path, ascending, and searched
    app.get("/backups?sort=path&direction=asc")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .equals("table.rows.0.cells.path", older.as_str())
        .equals("table.sort.column", "path");
    let day = &newer[backup::NAME.len() + 1..backup::NAME.len() + 11];
    app.get(format!("/backups?search={day}"))
        .acting_as(&admin)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1);
    Ok(())
}

#[laravel::test]
async fn the_page_queues_backups_and_restores(app: Application) -> laravel::Result<()> {
    let _turn = backups_directory().await;
    let admin = user("admin@example.com", true).await?;
    let member = user("member@example.com", false).await?;
    let listed = archive(1, &[("db-dumps/postgresql-m3ue.sql", b"CREATE TABLE t ();")]);
    let queue = queue::fake().only::<CreateBackup>().only::<RestoreBackup>();

    app.post("/backups")
        .acting_as(&member)
        .form([("include_files", "1")])
        .await
        .assert_forbidden();
    queue.assert_nothing_pushed();

    app.post("/backups")
        .acting_as(&admin)
        .from("/backups")
        .form([("include_files", "1")])
        .await
        .assert_redirect_to("/backups");
    queue.assert_pushed_where::<CreateBackup>(|job| job.include_files && job.prune.is_none());

    app.post("/backups/restore")
        .acting_as(&admin)
        .from("/backups")
        .form([("backup", "m3u-editor-backups/missing.zip")])
        .await
        .assert_redirect_back_with_errors(&["backup"]);
    app.post("/backups/restore")
        .acting_as(&admin)
        .from("/backups")
        .form([("backup", listed.as_str())])
        .await
        .assert_redirect_to("/backups");
    queue.assert_pushed_where::<RestoreBackup>(|job| job.path == listed);
    Ok(())
}

#[laravel::test]
async fn admins_upload_download_and_delete_backups(app: Application) -> laravel::Result<()> {
    let _turn = backups_directory().await;
    let admin = user("admin@example.com", true).await?;
    let member = user("member@example.com", false).await?;

    let mut zip = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut zip);
        writer.start_file("db-dumps/postgresql-m3ue.sql", zip::write::SimpleFileOptions::default())?;
        writer.write_all(b"CREATE TABLE t ();")?;
        writer.finish()?;
    }
    app.post("/backups/upload")
        .acting_as(&admin)
        .from("/backups")
        .attach("backup", Attachment::from_data(zip.into_inner(), "My Backup.zip"))
        .await
        .assert_redirect_to("/backups");
    assert!(exists("m3u-editor-backups/My Backup.zip"));

    let first = archive(2, &[("db-dumps/postgresql-m3ue.sql", b"CREATE TABLE t ();")]);
    let second = archive(1, &[("db-dumps/postgresql-m3ue.sql", b"CREATE TABLE t ();")]);

    let download = app
        .get(format!("/backups/{}/download", key(&first)))
        .acting_as(&admin)
        .await;
    download.assert_ok();
    assert!(
        download
            .header("content-disposition")
            .unwrap_or_default()
            .contains(&first[backup::NAME.len() + 1..]),
        "{:?}",
        download.header("content-disposition")
    );
    app.get(format!("/backups/{}/download", key(&first)))
        .acting_as(&member)
        .await
        .assert_forbidden();
    // Only a listed archive is reachable
    app.get(format!("/backups/{}/download", key("m3u-editor-backups/../../.env")))
        .acting_as(&admin)
        .await
        .assert_not_found();

    app.delete(format!("/backups/{}", key(&first)))
        .acting_as(&member)
        .await
        .assert_forbidden();
    assert!(exists(&first));
    app.delete(format!("/backups/{}", key(&first)))
        .acting_as(&admin)
        .from("/backups")
        .await
        .assert_redirect_to("/backups");
    assert!(!exists(&first));

    app.delete("/backups")
        .acting_as(&admin)
        .from("/backups")
        .json(serde_json::json!({"keys": [key(&second), key("m3u-editor-backups/My Backup.zip")]}))
        .await
        .assert_redirect_to("/backups");
    assert!(!exists(&second));
    assert!(!exists("m3u-editor-backups/My Backup.zip"));
    Ok(())
}

#[laravel::test]
async fn pruning_deletes_past_the_limits(_app: Application) -> laravel::Result<()> {
    let _turn = backups_directory().await;
    let dump: &[(&str, &[u8])] = &[("db-dumps/postgresql-m3ue.sql", b"CREATE TABLE t ();")];

    // Older than the retention period
    let old = archive(10, dump);
    let recent = archive(1, dump);
    backup::prune(0, 5, None).await?;
    assert!(!exists(&old) && exists(&recent));

    // Both limits off keeps everything
    let ancient = archive(100, dump);
    backup::prune(0, 0, None).await?;
    assert!(exists(&ancient));

    // The newest `max`, less any past the retention period, without deleting one twice
    let oldest = archive(20, dump);
    backup::prune(2, 5, None).await?;
    assert!(!exists(&oldest) && !exists(&ancient) && exists(&recent));

    // Nothing goes until the backup the prune follows exists
    let expired = archive(10, dump);
    let since = laravel::now().timestamp();
    backup::prune(1, 5, Some(since)).await?;
    assert!(exists(&expired) && exists(&recent));
    let replacement = archive(0, dump);
    backup::prune(1, 5, Some(since - SignedDuration::from_secs(1))).await?;
    assert!(exists(&replacement) && !exists(&expired) && !exists(&recent));
    Ok(())
}

#[laravel::test]
async fn a_backup_dumps_the_database_and_tells_the_admin(_app: Application) -> laravel::Result<()> {
    let _turn = backups_directory().await;
    let admin = user("admin@example.com", true).await?;

    let created = backup::create(false).await?;
    assert!(created, "{:?}", bell(admin.id).await?);

    let entries = backup::list().await?;
    assert_eq!(entries.len(), 1, "{entries:?}");
    let zip = std::fs::File::open(app::support::storage::local_disk().join(&entries[0].path))?;
    let zip = zip::ZipArchive::new(zip)?;
    let names: Vec<String> = zip
        .file_names()
        .filter_map(|name| name.ok().map(|name| name.into_owned()))
        .collect();
    assert!(
        names
            .iter()
            .any(|name| name.starts_with("db-dumps/postgresql-") && name.ends_with(".sql")),
        "{names:?}"
    );
    assert_eq!(
        bell(admin.id).await?,
        [("Backup created".to_owned(), "Backup created successfully".to_owned())]
    );

    // A scheduled backup prunes after, to its limits
    let old = archive(30, &[("db-dumps/postgresql-m3ue.sql", b"CREATE TABLE t ();")]);
    CreateBackup {
        include_files: false,
        prune: Some(app::jobs::BackupPrune {
            max_backups: 0,
            delete_after_days: 7,
        }),
    }
    .dispatch_sync()
    .await?;
    // (one or two archives: a second backup in the same second replaces the first)
    assert!(!exists(&old));
    assert!(matches!(backup::list().await?.len(), 1 | 2));
    Ok(())
}

#[laravel::test]
async fn a_restore_refuses_a_dump_with_a_shell_command_before_dropping_anything(
    _app: Application,
) -> laravel::Result<()> {
    let _turn = backups_directory().await;
    let admin = user("admin@example.com", true).await?;
    let processes = process::fake();
    let path = archive(
        1,
        &[(
            "db-dumps/postgresql-m3ue.sql",
            b"CREATE TABLE t ();\nSELECT 1; \\! touch /tmp/pwned\n",
        )],
    );

    RestoreBackup { path: path.clone() }.dispatch_sync().await?;

    let bell = bell(admin.id).await?;
    assert_eq!(bell.len(), 1, "{bell:?}");
    assert_eq!(bell[0].0, "Backup restore failed");
    assert!(
        bell[0].1.starts_with(&format!(
            "Backup restore (\"{path}\") failed: The dump contains the psql meta-command `\\!` on line 2."
        )),
        "{}",
        bell[0].1
    );
    processes.assert_not_ran("*psql*").assert_not_ran("* migrate --force");
    // Nothing was dropped
    assert_eq!(User::query().filter(col("id").eq(admin.id)).count().await?, 1);
    Ok(())
}

#[laravel::test]
async fn a_restore_refuses_a_backup_from_before_v0_14_0_before_dropping_anything(
    _app: Application,
) -> laravel::Result<()> {
    let _turn = backups_directory().await;
    let admin = user("admin@example.com", true).await?;
    let processes = process::fake();
    let path = archive(
        1,
        &[(
            "db-dumps/postgresql-m3ue.sql",
            b"CREATE TABLE public.migrations ();\nCOPY public.migrations (id, migration, batch) FROM stdin;\n1\t2026_09_01_000000_older\t1\n\\.\n",
        )],
    );

    RestoreBackup { path: path.clone() }.dispatch_sync().await?;

    assert_eq!(
        bell(admin.id).await?,
        [(
            "Backup restore failed".to_owned(),
            format!(
                "Backup restore (\"{path}\") failed: The backup \"{path}\" is from a version of M3U Editor older than v0.14.0, which this version can't restore. Restore it on v0.14.9 first, then upgrade, or pick a newer backup."
            )
        )]
    );
    processes.assert_not_ran("*psql*").assert_not_ran("* migrate --force");
    // Nothing was dropped
    assert_eq!(User::query().filter(col("id").eq(admin.id)).count().await?, 1);
    Ok(())
}

/// v0.14.0's last migration, which a restorable dump records.
const BASELINE_MIGRATION: &str = "2026_10_28_081405_add_auto_sort_categories_to_playlists";

/// The file a faked `psql` or `pg_restore` was handed in `flag` (`--file` takes the next
/// argument, `--use-list=` its own value), read while it still exists.
fn handed_file(process: &Invocation, flag: &str) -> String {
    let arguments: Vec<String> = process
        .arguments()
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    let path = match flag.strip_suffix('=') {
        Some(_) => arguments.iter().find_map(|argument| argument.strip_prefix(flag)),
        None => arguments
            .iter()
            .position(|argument| argument == flag)
            .and_then(|index| arguments.get(index + 1))
            .map(String::as_str),
    };
    std::fs::read_to_string(path.expect("the file argument")).expect("the handed file")
}

#[laravel::test]
async fn a_restore_imports_a_plain_dump_without_its_extension_comments(_app: Application) -> laravel::Result<()> {
    let _turn = backups_directory().await;
    user("admin@example.com", true).await?;
    let imported = Arc::new(Mutex::new(String::new()));
    let processes = process::fake().with("*psql*", {
        let imported = Arc::clone(&imported);
        move |process: &Invocation| {
            *imported.lock().unwrap() = handed_file(process, "--file");
            process::result()
                .error_output("psql:/dump.sql:3: ERROR:  relation \"t\" already exists\n")
                .exit_code(3)
        }
    });
    let dump = format!(
        "CREATE EXTENSION IF NOT EXISTS pg_trgm WITH SCHEMA public;\n\
         COMMENT ON EXTENSION pg_trgm IS 'text similarity measurement and index searching based on trigrams';\n\
         CREATE TABLE t ();\n\
         COPY public.migrations (id, migration, batch) FROM stdin;\n\
         1\t{BASELINE_MIGRATION}\t1\n\
         \\.\n"
    );
    let path = archive(1, &[("db-dumps/postgresql-m3ue.sql", dump.as_bytes())]);

    // The failed import leaves no users table to find the admin in, which mustn't fail the job too
    RestoreBackup { path }.dispatch_sync().await?;

    let imported = imported.lock().unwrap().clone();
    assert_eq!(
        imported,
        dump.replace(
            "COMMENT ON EXTENSION pg_trgm IS 'text similarity measurement and index searching based on trigrams';\n",
            ""
        )
    );
    processes.assert_not_ran("* migrate --force");
    Ok(())
}

#[laravel::test]
async fn a_restore_leaves_the_extension_comments_out_of_a_custom_format_dump(_app: Application) -> laravel::Result<()> {
    let _turn = backups_directory().await;
    user("admin@example.com", true).await?;
    let list = Arc::new(Mutex::new(String::new()));
    let _processes = process::fake()
        .with(
            "*pg_restore --data-only*",
            format!("COPY public.migrations (id, migration, batch) FROM stdin;\n1\t{BASELINE_MIGRATION}\t1\n\\.\n"),
        )
        .with(
            "*pg_restore --list*",
            ";\n; Archive created at 2026-12-22 10:00:00 UTC\n;\n\
             3; 3079 16385 EXTENSION - pg_trgm \n\
             4521; 0 0 COMMENT - EXTENSION pg_trgm \n\
             215; 1259 16390 TABLE public t m3ue\n",
        )
        .with("*pg_restore --no-password*", {
            let list = Arc::clone(&list);
            move |process: &Invocation| {
                *list.lock().unwrap() = handed_file(process, "--use-list=");
                process::result()
            }
        });
    let path = archive(
        1,
        &[(
            "db-dumps/postgresql-m3ue.sql",
            b"PGDMP\x01\x0e\x00CREATE TABLE public.t ();",
        )],
    );

    RestoreBackup { path }.dispatch_sync().await?;

    assert_eq!(
        *list.lock().unwrap(),
        ";\n; Archive created at 2026-12-22 10:00:00 UTC\n;\n\
         3; 3079 16385 EXTENSION - pg_trgm \n\
         215; 1259 16390 TABLE public t m3ue\n"
    );
    Ok(())
}

#[laravel::test]
async fn a_restore_refuses_an_archive_without_dumps(_app: Application) -> laravel::Result<()> {
    let _turn = backups_directory().await;
    let admin = user("admin@example.com", true).await?;
    let _processes = process::fake();
    let empty = archive(2, &[("epg/guide.xml", b"<tv/>")]);
    let blank = archive(1, &[("db-dumps/postgresql-m3ue.sql", b"")]);

    RestoreBackup { path: empty.clone() }.dispatch_sync().await?;
    RestoreBackup { path: blank.clone() }.dispatch_sync().await?;

    let bodies: Vec<String> = bell(admin.id).await?.into_iter().map(|(_, body)| body).collect();
    assert_eq!(
        bodies,
        [
            format!("Backup restore (\"{empty}\") failed: The backup \"{empty}\" contains no database dumps."),
            format!("Backup restore (\"{blank}\") failed: The database dump \"postgresql-m3ue.sql\" is empty."),
        ]
    );
    Ok(())
}

#[laravel::test]
async fn a_playlist_backs_up_before_its_chunks_import(_app: Application) -> laravel::Result<()> {
    let _turn = backups_directory().await;
    let owner = user("owner@example.com", true).await?;
    let playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Playlist")
                .set("uuid", format!("uuid-{}", laravel::str::random(8)))
                .set("url", "http://provider.test/playlist.m3u")
                .set("user_id", owner.id),
            "id",
        )
        .await?;
    let queue = queue::fake().only::<ImportPlaylistChunks>();
    let stage_file = std::env::temp_dir().join(format!("stage-{}.jsonl", laravel::str::random(8)));
    let options = |stage_file: &PathBuf| -> laravel::Result<_> {
        Ok(serde_json::from_value(serde_json::json!({
            "playlist_id": playlist_id,
            "user_id": owner.id,
            "batch_no": "batch-1",
            "stage_file": stage_file,
            "live_chunks": 1,
            "vod_chunks": 0,
        }))?)
    };

    // A playlist deleted since gets no backup, and its staged rows go
    std::fs::write(&stage_file, "")?;
    BackupBeforePlaylistImport {
        playlist_id: playlist_id + 1000,
        options: options(&stage_file)?,
        context: Default::default(),
    }
    .dispatch_sync()
    .await?;
    queue.assert_nothing_pushed();
    assert!(!stage_file.exists());
    assert!(backup::list().await?.is_empty());

    BackupBeforePlaylistImport {
        playlist_id,
        options: options(&stage_file)?,
        context: Default::default(),
    }
    .dispatch_sync()
    .await?;
    assert_eq!(backup::list().await?.len(), 1);
    queue.assert_pushed_where::<ImportPlaylistChunks>(|job| job.options.playlist_id == playlist_id);
    Ok(())
}

#[laravel::test]
async fn a_backup_waits_for_its_turn_without_failing_the_import(app: Application) -> laravel::Result<()> {
    let _turn = backups_directory().await;
    let owner = user("owner@example.com", true).await?;
    let playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Playlist")
                .set("uuid", format!("uuid-{}", laravel::str::random(8)))
                .set("url", "http://provider.test/playlist.m3u")
                .set("user_id", owner.id),
            "id",
        )
        .await?;
    let queue = queue::fake().only::<ImportPlaylistChunks>();
    let stage_file = std::env::temp_dir().join(format!("stage-{}.jsonl", laravel::str::random(8)));
    std::fs::write(&stage_file, "")?;
    let job = || -> laravel::Result<_> {
        Ok(BackupBeforePlaylistImport {
            playlist_id,
            options: serde_json::from_value(serde_json::json!({
                "playlist_id": playlist_id,
                "user_id": owner.id,
                "batch_no": "batch-1",
                "stage_file": stage_file,
                "live_chunks": 1,
                "vod_chunks": 0,
            }))?,
            context: Default::default(),
        })
    };

    // Waiting is bounded by time, ending before a sync counts as stuck (240 minutes by
    // default), and only real failures count toward the limit
    for options in [
        <CreateBackup as queue::Job>::options(),
        <BackupBeforePlaylistImport as queue::Job>::options(),
    ] {
        assert_eq!(options.tries, None);
        assert_eq!(options.max_errors, Some(2));
        assert_eq!(options.retry_for.map(|window| window.as_secs()), Some(210 * 60));
    }

    // Another backup holds the overlap lock, so the backup is released well past its old tries
    let overlap = "laravel-queue-overlap:backup.create:create-backup";
    CacheLock::force_release(overlap).await;
    let lock = CacheLock::try_acquire(overlap, 3600).await.expect("the overlap lock");
    app.job(job()?).attempt(5).await.assert_released_after(15.seconds());
    queue.assert_nothing_pushed();
    assert!(backup::list().await?.is_empty());

    // Its turn comes, and the import goes on
    lock.release().await;
    app.job(job()?).attempt(6).await.assert_succeeded();
    assert_eq!(backup::list().await?.len(), 1);
    queue.assert_pushed_where::<ImportPlaylistChunks>(|job| job.options.playlist_id == playlist_id);
    Ok(())
}
