//! `db:import-sqlite`: an old SQLite install's rows copied into the migrated PostgreSQL schema,
//! settings merged over the defaults, orphans cleared as their keys would have, the keys back on.

use laravel::db::{self, col};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

/// An old install: its own (older) columns, a channel whose group is gone, a setting saved as
/// JSON null, and one of the migrations this version squashed.
fn old_install() -> std::path::PathBuf {
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/test-storage/sqlite");
    std::fs::create_dir_all(&directory).expect("a directory");
    let path = directory.join(format!("{}.sqlite", laravel::str::uuid()));
    let sqlite = rusqlite::Connection::open(&path).expect("a database");
    sqlite
        .execute_batch(
            r#"
            CREATE TABLE users (id integer primary key, name varchar, email varchar, password varchar, created_at datetime, updated_at datetime);
            INSERT INTO users VALUES (7, 'Old Admin', 'old@example.test', 'hash', '2024-01-02 03:04:05', '2024-01-02 03:04:05');
            CREATE TABLE playlists (id integer primary key, name varchar, uuid varchar, user_id integer, url varchar, retired_column varchar);
            INSERT INTO playlists VALUES (3, 'Provider', '5b1c2f0e-8a8e-4a43-9a5e-0f0c3b9a1c11', 7, 'http://lists.example.test/a.m3u', 'gone');
            CREATE TABLE groups (id integer primary key, name varchar, user_id integer, playlist_id integer, custom tinyint(1));
            INSERT INTO groups VALUES (11, 'News', 7, 3, 0);
            CREATE TABLE channels (id integer primary key, title varchar, name varchar, enabled tinyint(1), user_id integer, playlist_id integer, group_id integer, info text, is_vod tinyint(1));
            INSERT INTO channels VALUES (21, 'CNN', 'CNN', 1, 7, 3, 11, '{"plot": "News"}', 0);
            INSERT INTO channels VALUES (22, 'Lost', 'Lost', 0, 7, 3, 99, NULL, 0);
            INSERT INTO channels VALUES (23, 'CNN 2', 'CNN 2', 1, 7, 3, 11, NULL, 0);
            CREATE TABLE channel_failovers (id integer primary key, user_id integer, channel_id integer, channel_failover_id integer, sort integer);
            INSERT INTO channel_failovers VALUES (31, 7, 21, 23, 1);
            CREATE TABLE settings (id integer primary key, "group" varchar, name varchar, locked tinyint(1), payload text);
            INSERT INTO settings VALUES (1, 'general', 'content_width', 0, '"screen-lg"');
            INSERT INTO settings VALUES (2, 'general', 'admin_nav_layout', 0, 'null');
            CREATE TABLE migrations (id integer primary key, migration varchar, batch integer);
            INSERT INTO migrations VALUES (1, '0001_01_01_000000_create_users_table', 1);
            "#,
        )
        .expect("the old install");
    path
}

#[laravel::test]
async fn an_old_sqlite_install_moves_into_postgres(app: Application) -> laravel::Result<()> {
    let path = old_install();
    let defaults = db::table("settings").count().await?;
    assert!(defaults > 100);

    app.command(&format!("db:import-sqlite {}", path.display()))
        .await
        .assert_successful();

    let user: Option<(i64, String)> = db::table("users").select(["id", "email"]).first().await?;
    assert_eq!(user, Some((7, "old@example.test".to_owned())));
    let channels: Vec<(i64, bool, Option<i64>, Option<Value>)> = db::table("channels")
        .select(["id", "enabled", "group_id", "info"])
        .order_by(col("id").asc())
        .get()
        .await?;
    // The channel whose group is gone went with it, as its key's cascade would have
    assert_eq!(
        channels,
        vec![
            (21, true, Some(11), Some(json!({"plot": "News"}))),
            (23, true, Some(11), None),
        ]
    );
    // PHP never recorded who made a link, so an auto-merge may take it over
    let links: Vec<(i64, i64, bool)> = db::table("channel_failovers")
        .select(["channel_id", "channel_failover_id", "origin_unknown"])
        .get()
        .await?;
    assert_eq!(links, [(21, 23, true)]);

    // Merged over the defaults: the old values win, the rest stay
    assert_eq!(db::table("settings").count().await?, defaults);
    let setting = |name: &'static str| async move {
        db::table("settings")
            .filter(col("name").eq(name))
            .value::<Value>("payload")
            .await
    };
    assert_eq!(setting("content_width").await?, Some(json!("screen-lg")));
    assert_eq!(setting("admin_nav_layout").await?, Some(Value::Null));

    // The keys are back, and the sequences past the copied ids
    let keys: i64 = db::query!("SELECT COUNT(*) FROM pg_constraint WHERE contype = 'f'")
        .scalar()
        .await?
        .unwrap_or(0);
    assert!(keys > 50);
    let next: Option<i64> = db::query!("SELECT nextval('channels_id_seq')").scalar().await?;
    assert_eq!(next, Some(24));

    // Once there are users, only --force replaces them
    app.command(&format!("db:import-sqlite {}", path.display()))
        .await
        .assert_failed();
    app.command(&format!("db:import-sqlite {} --force", path.display()))
        .await
        .assert_successful();
    assert_eq!(db::table("users").count().await?, 1);
    let _ = std::fs::remove_file(path);
    Ok(())
}
