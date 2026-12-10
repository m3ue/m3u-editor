//! The work the editor's callbacks used to finish once a worker run ended, now done by the run
//! itself: a Find & Replace run's notification and chain (`FindReplaceRun`), a playlist
//! attribute copy's finish (`PlaylistAttributesCopied`), and an ad-hoc media source rebuild's
//! STRM refresh (`MediaSourcesMatched`).

use app::jobs::{CopyAttributesToPlaylist, FindAndReplace, SyncSeriesStrm, SyncVodStrm};
use app::playlist::copy_attributes::{Migration, Options as CopyOptions, Pair};
use app::playlist::find_replace::{Options, Scope};
use app::playlist::follow_ups;
use app::support::callbacks;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::Value;

async fn user() -> laravel::Result<i64> {
    db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.test")
                .set("password", "secret"),
            "id",
        )
        .await
}

async fn playlist(user_id: i64, name: &str, values: Values) -> laravel::Result<i64> {
    db::table("playlists")
        .insert_get_id(
            values
                .set("name", name)
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user_id),
            "id",
        )
        .await
}

async fn channel(user_id: i64, playlist_id: i64, name: &str) -> laravel::Result<i64> {
    db::table("channels")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("title", name)
                .set("user_id", user_id)
                .set("playlist_id", playlist_id)
                .set("enabled", true)
                .set("is_vod", false),
            "id",
        )
        .await
}

/// The user's notifications (title, body), oldest first.
async fn notifications(user_id: i64) -> laravel::Result<Vec<(String, String)>> {
    let rows: Vec<(Value,)> = db::table("notifications")
        .select(["data"])
        .filter(col("notifiable_id").eq(user_id))
        .order_by(col("created_at").asc())
        .get()
        .await?;
    Ok(rows
        .into_iter()
        .map(|(data,)| {
            let text = |key: &str| data[key].as_str().unwrap_or_default().to_owned();
            (text("title"), text("body"))
        })
        .collect())
}

fn group_find_replace(user_id: i64, find: &str, use_regex: bool, context: Value) -> FindAndReplace {
    FindAndReplace {
        options: Options {
            target: "groups".into(),
            reset: false,
            column: None,
            use_regex,
            find_replace: find.into(),
            replace_with: String::new(),
            scope: Scope {
                ids: Some(Vec::new()),
                user_id: Some(user_id),
                ..Scope::default()
            },
        },
        timezone: None,
        context,
    }
}

// The editor callbacks fake is process wide, so only this test records with it
#[laravel::test]
async fn notifies_and_resumes_a_find_and_replace_chain(_app: Application) -> laravel::Result<()> {
    let editor = callbacks::fake();
    let user_id = user().await?;
    let context = |notify: bool, chain: Value| json!({"job": "App\\Jobs\\GroupFindAndReplace", "user_id": user_id, "notify": notify, "chain": chain});

    group_find_replace(user_id, "x", false, context(true, json!("chain-state")))
        .dispatch_sync()
        .await?;
    let sent = notifications(user_id).await?;
    assert_eq!(sent.len(), 1);
    let (title, body) = &sent[0];
    assert_eq!(title, "Find & Replace completed");
    assert!(
        body.starts_with("Group find & replace has completed successfully. Operation completed in ")
            && body.ends_with(" seconds and updated 0 groups."),
        "{body}"
    );
    assert_eq!(
        editor.take(),
        [(
            "App\\Jobs\\RustWorker\\PanelJobRequested@handle".to_owned(),
            json!({"job": "resume_chain", "data": {"chain": "chain-state"}}),
        )]
    );

    // A silent run outside a chain: nothing to send or resume
    group_find_replace(user_id, "x", false, context(false, Value::Null))
        .dispatch_sync()
        .await?;
    assert_eq!(notifications(user_id).await?.len(), 1);
    assert!(editor.take().is_empty());

    // A failed run runs the chain's catch callbacks and notifies nothing
    group_find_replace(user_id, "(", true, context(true, json!("chain-state")))
        .dispatch_sync()
        .await?;
    assert_eq!(notifications(user_id).await?.len(), 1);
    let pushed = editor.take();
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].1["job"], json!("fail_chain"));
    assert_eq!(pushed[0].1["data"]["chain"], json!("chain-state"));
    Ok(())
}

fn copy(source_id: i64, target_id: i64, user_id: i64, migration: Option<Migration>) -> CopyAttributesToPlaylist {
    let migration_mode = migration.is_some();
    CopyAttributesToPlaylist {
        options: CopyOptions {
            source_id,
            target_id,
            target_user_id: user_id,
            mapping: Vec::new(),
            match_attributes: vec!["stream_id".into()],
            create_if_missing: false,
            overwrite: true,
            migration,
        },
        timezone: None,
        context: json!({"source_id": source_id, "target_id": target_id, "migration_mode": migration_mode}),
    }
}

#[laravel::test]
async fn notifies_once_the_copy_is_written(_app: Application) -> laravel::Result<()> {
    let user_id = user().await?;
    let source = playlist(user_id, "Old", Values::new()).await?;
    let target = playlist(user_id, "New", Values::new()).await?;

    copy(source, target, user_id, None).dispatch_sync().await?;

    assert_eq!(
        notifications(user_id).await?,
        [(
            "Playlist settings copied".to_owned(),
            "\"Old\" settings have been copied successfully. 0 channels updated on target \"New\".".to_owned(),
        )]
    );
    Ok(())
}

#[laravel::test]
async fn moves_custom_group_tags_and_summarizes_a_migration(_app: Application) -> laravel::Result<()> {
    let user_id = user().await?;
    let source = playlist(user_id, "TV-1", Values::new()).await?;
    let target = playlist(user_id, "TV-2", Values::new()).await?;
    let source_zee = channel(user_id, source, "Zee TV").await?;
    let target_zee = channel(user_id, target, "Zee TV").await?;
    let uuid = laravel::str::uuid().to_string();
    let custom_playlist: i64 = db::table("custom_playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Mine")
                .set("uuid", uuid.as_str())
                .set("user_id", user_id),
            "id",
        )
        .await?;
    db::table("channel_custom_playlist")
        .insert(
            Values::new()
                .set("channel_id", source_zee)
                .set("custom_playlist_id", custom_playlist),
        )
        .await?;
    let tag_id = app::custom_playlist::auto_sync::find_or_create_tag("Favorites", &uuid).await?;
    app::custom_playlist::auto_sync::attach_tag_to("App\\Models\\Channel", source_zee, tag_id).await?;

    let migration = Migration {
        pairs: vec![Pair {
            source_id: source_zee,
            target_id: target_zee,
            epg_channel_id: None,
            epg_confirmed: false,
        }],
        preserve_epg: false,
        disable_target_only: false,
        migrate_custom_playlists: true,
    };
    copy(source, target, user_id, Some(migration)).dispatch_sync().await?;

    let tagged: Vec<i64> = db::table("taggables")
        .filter(col("taggable_type").eq("App\\Models\\Channel"))
        .filter(col("taggable_id").eq(target_zee))
        .pluck("tag_id")
        .await?;
    assert_eq!(tagged, [tag_id]);
    // No attributes mapped: the pair is skipped, its custom playlist entry still repointed
    assert_eq!(
        notifications(user_id).await?,
        [(
            "Provider migration complete".to_owned(),
            "\"TV-1\" configuration migrated onto \"TV-2\". 0 channels updated, 1 skipped, 0 EPG mappings copied, 1 Custom Playlist entries repointed.".to_owned(),
        )]
    );
    Ok(())
}

#[laravel::test]
async fn refreshes_the_strm_files_a_playlist_syncs(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<SyncVodStrm>().only::<SyncSeriesStrm>();
    let user_id = user().await?;
    let vod_only = playlist(user_id, "VOD", Values::new().set("auto_sync_vod_stream_files", true)).await?;
    let neither = playlist(user_id, "None", Values::new()).await?;

    follow_ups::strm_refresh(vod_only).await?;
    follow_ups::strm_refresh(neither).await?;

    let vod = queue.pushed::<SyncVodStrm>();
    assert_eq!(vod.len(), 1);
    assert!(queue.pushed::<SyncSeriesStrm>().is_empty());
    Ok(())
}
