//! Sources: the user's provider playlists, with their counts, and the actions on them.

use app::jobs::{
    CopyAttributesToPlaylist, DuplicatePlaylist, ProcessPlaylistImport, RefreshDynamicGroups, RunFollowUps,
    RunPostProcess,
};
use app::models::User;
use app::playlist::follow_ups::FollowUp;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::json;

async fn user(email: &str) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn playlist(user: &User, name: &str, values: Values) -> laravel::Result<i64> {
    db::table("playlists")
        .insert_get_id(
            values
                .set("name", name)
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user.id),
            "id",
        )
        .await
}

/// `count` channels on the playlist, live or VOD, enabled or not.
async fn channels(user: &User, playlist_id: i64, count: usize, is_vod: bool, enabled: bool) -> laravel::Result<()> {
    for index in 0..count {
        db::table("channels")
            .insert(
                Values::new()
                    .set("name", format!("Channel {index}"))
                    .set("user_id", user.id)
                    .set("playlist_id", playlist_id)
                    .set("is_vod", is_vod)
                    .set("enabled", enabled),
            )
            .await?;
    }
    Ok(())
}

async fn status(playlist_id: i64) -> laravel::Result<String> {
    db::table("playlists")
        .select(["status"])
        .filter(col("id").eq(playlist_id))
        .first::<(String,)>()
        .await?
        .map(|(status,)| status)
        .or_abort(404)
}

#[laravel::test]
async fn users_list_their_own_sources_with_counts(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let news = playlist(
        &alice,
        "News",
        Values::new().set("status", "completed").set("xtream", true),
    )
    .await?;
    let sports = playlist(
        &alice,
        "Sports",
        Values::new()
            .set("status", "processing")
            .set("sync_interval", "not cron"),
    )
    .await?;
    playlist(&bob, "Bob's", Values::new()).await?;
    channels(&alice, news, 3, false, true).await?;
    channels(&alice, news, 2, false, false).await?;
    channels(&alice, news, 1, true, true).await?;
    channels(&alice, sports, 1, false, true).await?;

    app.get("/playlists")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("sources/Index")
        .equals("table.pagination.total", 2)
        .equals("table.rows.0.cells.name", "News")
        .equals("table.rows.0.cells.status", "Completed")
        .equals("table.rows.0.cells.live_channels_count", 5)
        .equals("table.rows.0.descriptions.live_channels_count", "Enabled: 3")
        .equals("table.rows.0.cells.vod_channels_count", 1)
        .equals("table.rows.0.cells.available_streams", "∞")
        // "24hr" syncs at midnight; an interval that isn't cron never does
        .satisfies("table.rows.0.cells.sync_interval", |next: String| {
            next.ends_with("00:00:00")
        })
        .equals("table.rows.1.cells.sync_interval", "N/A")
        .equals("table.rows.0.selectable", true)
        .equals("table.rows.1.selectable", false)
        .equals("table.poll", 3);

    // Sorted by a count, and searched
    app.get("/playlists?sort=live_channels_count&direction=asc")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.rows.0.cells.name", "Sports")
        .equals("table.sort.column", "live_channels_count");
    app.get("/playlists?search=spo")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.cells.name", "Sports");
    Ok(())
}

#[laravel::test]
async fn actions_reach_only_the_users_own_sources(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let news = playlist(&alice, "News", Values::new().set("status", "failed")).await?;
    let other = playlist(&bob, "Bob's", Values::new().set("status", "failed")).await?;

    app.post(format!("/playlists/{other}/reset"))
        .acting_as(&alice)
        .await
        .assert_not_found();
    app.post(format!("/playlists/{news}/reset"))
        .acting_as(&alice)
        .from("/playlists")
        .await
        .assert_redirect_to("/playlists");
    assert_eq!(status(news).await?, "pending");

    // The bulk reset skips sources that aren't the user's
    db::table("playlists")
        .filter(col("id").eq(news))
        .update(Values::new().set("status", "failed"))
        .await?;
    app.post("/playlists/reset")
        .acting_as(&alice)
        .from("/playlists")
        .json(json!({"keys": [news.to_string(), other.to_string()]}))
        .await
        .assert_redirect_to("/playlists");
    assert_eq!(status(news).await?, "pending");
    assert_eq!(status(other).await?, "failed");
    Ok(())
}

#[laravel::test]
async fn duplicating_queues_the_copy(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DuplicatePlaylist>();
    let alice = user("alice@example.com").await?;
    let news = playlist(&alice, "News", Values::new()).await?;

    app.post(format!("/playlists/{news}/duplicate"))
        .acting_as(&alice)
        .from("/playlists")
        .json(json!({}))
        .await
        .assert_invalid(&["name"]);
    app.post(format!("/playlists/{news}/duplicate"))
        .acting_as(&alice)
        .from("/playlists")
        .json(json!({"name": "News copy"}))
        .await
        .assert_redirect_to("/playlists");
    queue.assert_pushed_where::<DuplicatePlaylist>(|job| {
        job.options.playlist_id == news && job.options.name == "News copy"
    });
    Ok(())
}

#[laravel::test]
async fn links_go_to_the_sources_urls(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let news = playlist(&alice, "News", Values::new()).await?;
    let (uuid,): (String,) = db::table("playlists")
        .select(["uuid"])
        .filter(col("id").eq(news))
        .first()
        .await?
        .or_abort(404)?;

    app.get(format!("/playlists/{news}/links/epg-gzip"))
        .acting_as(&alice)
        .await
        .assert_redirect_contains(&format!("/{uuid}/epg.xml.gz"));
    app.get(format!("/playlists/{news}/links/nope"))
        .acting_as(&alice)
        .await
        .assert_not_found();
    // Its sync runs are listed
    app.get(format!("/playlists/{news}/sync-runs"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .component("playlists/SyncList");
    Ok(())
}

async fn exists(table: &str, column: &str, id: i64) -> laravel::Result<bool> {
    db::table(table).filter(col(column).eq(id)).exists().await
}

#[laravel::test]
async fn switches_save_auto_sync_and_guard_proxy(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let news = playlist(&alice, "News", Values::new().set("auto_sync", true)).await?;

    app.put(format!("/playlists/{news}/flags"))
        .acting_as(&alice)
        .from("/playlists")
        .json(json!({"auto_sync": false}))
        .await
        .assert_redirect_to("/playlists");
    let (auto_sync,): (bool,) = db::table("playlists")
        .select(["auto_sync"])
        .filter(col("id").eq(news))
        .first()
        .await?
        .or_abort(404)?;
    assert!(!auto_sync);

    // Proxy is for users who may use the proxy
    app.put(format!("/playlists/{news}/flags"))
        .acting_as(&alice)
        .json(json!({"enable_proxy": true}))
        .await
        .assert_forbidden();
    Ok(())
}

#[laravel::test]
async fn deleting_a_source_cleans_up_after_it(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<RunPostProcess>();
    let alice = user("alice@example.com").await?;
    let news = playlist(&alice, "News", Values::new().set("status", "completed")).await?;
    let busy = playlist(
        &alice,
        "Busy",
        Values::new()
            .set("status", "processing")
            .set("processing", json!({"live_processing": true})),
    )
    .await?;
    channels(&alice, news, 2, false, true).await?;
    let (uuid,): (String,) = db::table("playlists")
        .select(["uuid"])
        .filter(col("id").eq(news))
        .first()
        .await?
        .or_abort(404)?;

    let post_process: i64 = db::table("post_processes")
        .insert_get_id(
            Values::new()
                .set("name", "On delete")
                .set("user_id", alice.id)
                .set("event", "deleted")
                .set("enabled", true)
                .set("metadata", json!({})),
            "id",
        )
        .await?;
    db::table("processables")
        .insert(
            Values::new()
                .set("post_process_id", post_process)
                .set("processable_type", "playlist")
                .set("processable_id", news),
        )
        .await?;
    db::table("short_urls")
        .insert(
            Values::new()
                .set("destination_url", format!("http://localhost/{uuid}/playlist.m3u"))
                .set("url_key", "abc")
                .set("default_short_url", "http://localhost/s/abc")
                .set("single_use", false)
                .set("track_visits", false),
        )
        .await?;

    // Not while it processes
    app.delete(format!("/playlists/{busy}"))
        .acting_as(&alice)
        .await
        .assert_forbidden();

    app.delete(format!("/playlists/{news}"))
        .acting_as(&alice)
        .from("/playlists")
        .await
        .assert_redirect_to("/playlists");
    assert!(!exists("playlists", "id", news).await?);
    assert!(!exists("channels", "playlist_id", news).await?);
    assert!(!exists("processables", "processable_id", news).await?);
    assert!(
        !db::table("short_urls")
            .filter(col("destination_url").contains(&uuid))
            .exists()
            .await?
    );
    queue.assert_pushed_where::<RunPostProcess>(|job| {
        job.post_process_id == post_process
            && job
                .target
                .attributes
                .as_ref()
                .is_some_and(|attributes| attributes.name == "News")
    });

    // The bulk delete leaves what can't be selected
    app.delete("/playlists")
        .acting_as(&alice)
        .from("/playlists")
        .json(json!({"keys": [busy.to_string()]}))
        .await
        .assert_redirect_to("/playlists");
    assert!(exists("playlists", "id", busy).await?);
    Ok(())
}

/// A playlist column, read as `T`.
async fn column<T: db::FromRow>(name: &str, playlist_id: i64) -> laravel::Result<T> {
    db::table("playlists")
        .select([name])
        .filter(col("id").eq(playlist_id))
        .first::<T>()
        .await?
        .or_abort(404)
}

#[laravel::test]
async fn editing_a_source_shows_its_form(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let news = playlist(
        &alice,
        "News",
        Values::new().set("auto_sync", true).set("sync_interval", "0 3 * * *"),
    )
    .await?;

    app.get(format!("/playlists/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("sources/Edit")
        .equals("title", "News")
        .equals("form.url", format!("/playlists/{news}"))
        .equals("form.tabs.0.name", "general")
        .equals("form.tabs.1.name", "auth")
        .equals("form.tabs.2.name", "type")
        .equals("form.tabs.3.name", "scheduling")
        .equals("form.values.default_auth_mode", "uuid")
        .equals("form.values.name", "News")
        .equals("form.values.edit_uuid", false)
        .equals("form.values.auto_resync_retries", 3)
        .satisfies("form.tabs.3.sections.0.fields.2.help", |help: String| {
            help.starts_with("Next scheduled sync: ") && help.ends_with("03:00:00")
        })
        .equals("form.tabs.3.sections.0.fields.5.input.content", "Never")
        // Laid out as the panel's grids, with the cron helper on the schedule
        .equals("form.tabs.0.sections.0.columns", 3)
        .equals("form.tabs.0.sections.0.fields.1.column_span", json!({"columns": 2}))
        .equals("form.tabs.3.sections.0.columns", 2)
        .equals("form.tabs.3.sections.0.fields.2.column_span", "full")
        .equals("form.tabs.3.sections.0.fields.2.input.type", "cron");

    app.get(format!("/playlists/{news}/edit"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn saving_a_source_updates_what_the_form_sent(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let news = playlist(
        &alice,
        "News",
        Values::new().set("auto_sync", true).set("sync_interval", "0 3 * * *"),
    )
    .await?;
    let epg: i64 = db::table("epgs")
        .insert_get_id(Values::new().set("name", "Guide").set("user_id", alice.id), "id")
        .await?;
    for name in ["Guide -> News mapping", "My own name"] {
        db::table("epg_maps")
            .insert(
                Values::new()
                    .set("name", name)
                    .set("uuid", laravel::str::uuid().to_string())
                    .set("user_id", alice.id)
                    .set("epg_id", epg)
                    .set("playlist_id", news),
            )
            .await?;
    }

    // A rename, with the schedule hidden (so not sent) and kept
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .from(&format!("/playlists/{news}/edit"))
        .json(json!({"name": "World", "auto_sync": false, "auto_resync_retries": 5}))
        .await
        .assert_redirect_to(format!("/playlists/{news}/edit"));
    let (name, auto_sync, interval, retries): (String, bool, String, i16) = db::table("playlists")
        .select(["name", "auto_sync", "sync_interval", "auto_resync_retries"])
        .filter(col("id").eq(news))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(
        (name.as_str(), auto_sync, interval.as_str(), retries),
        ("World", false, "0 3 * * *", 5)
    );
    let mut names: Vec<String> = db::table("epg_maps")
        .filter(col("playlist_id").eq(news))
        .pluck("name")
        .await?;
    names.sort();
    assert_eq!(names, ["Guide -> World mapping", "My own name"]);

    // An empty schedule is midnight; one that never runs is refused
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"auto_sync": true, "sync_interval": null}))
        .await;
    let (interval,): (String,) = column("sync_interval", news).await?;
    assert_eq!(interval, "0 0 * * *");
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"sync_interval": "0 0 31 2 *", "auto_resync_retries": 11}))
        .await
        .assert_invalid(&["sync_interval", "auto_resync_retries"]);
    Ok(())
}

#[laravel::test]
async fn short_urls_follow_their_switch_and_the_uuid(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let news = playlist(&alice, "News", Values::new()).await?;
    let other = playlist(&alice, "Other", Values::new()).await?;
    let (taken,): (String,) = column("uuid", other).await?;
    let short_urls = |uuid: String| async move {
        db::table("short_urls")
            .filter(col("destination_url").contains(uuid.as_str()))
            .count()
            .await
    };

    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"short_urls_enabled": true}))
        .await
        .assert_redirect();
    let (uuid, stored): (String, Option<serde_json::Value>) = db::table("playlists")
        .select(["uuid", "short_urls"])
        .filter(col("id").eq(news))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(short_urls(uuid.clone()).await?, 4);
    let stored = stored.unwrap_or_default();
    let kinds: Vec<&str> = stored
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|url| url["type"].as_str())
        .collect();
    assert_eq!(kinds, ["m3u", "hdhr", "epg", "epg_zip"]);

    // A new UUID moves them
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"uuid": "my-news"}))
        .await
        .assert_redirect();
    assert_eq!(short_urls(uuid).await?, 0);
    assert_eq!(short_urls("my-news".to_owned()).await?, 4);

    // A UUID must be free and well formed
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"uuid": taken}))
        .await
        .assert_invalid(&["uuid"]);
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"uuid": "no spaces!"}))
        .await
        .assert_invalid(&["uuid"]);

    // Off removes them
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"short_urls_enabled": false}))
        .await
        .assert_redirect();
    assert_eq!(short_urls("my-news".to_owned()).await?, 0);
    let (stored,): (Option<serde_json::Value>,) = column("short_urls", news).await?;
    assert!(stored.is_none());
    Ok(())
}

async fn playlist_auth(user: &User, name: &str) -> laravel::Result<i64> {
    db::table("playlist_auths")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("user_id", user.id)
                .set("username", name)
                .set("password", "unused"),
            "id",
        )
        .await
}

async fn assigned_to(playlist_id: i64) -> laravel::Result<Vec<i64>> {
    db::table("authenticatables")
        .filter(col("authenticatable_type").eq("playlist") & col("authenticatable_id").eq(playlist_id))
        .order_by(col("playlist_auth_id").asc())
        .pluck("playlist_auth_id")
        .await
}

#[laravel::test]
async fn sources_take_only_the_owners_free_auths(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let news = playlist(&alice, "News", Values::new()).await?;
    let sports = playlist(&alice, "Sports", Values::new()).await?;
    let free = playlist_auth(&alice, "Free").await?;
    let used = playlist_auth(&alice, "Used").await?;
    let bobs = playlist_auth(&bob, "Bob's").await?;
    db::table("authenticatables")
        .insert(
            Values::new()
                .set("playlist_auth_id", used)
                .set("authenticatable_type", "playlist")
                .set("authenticatable_id", sports),
        )
        .await?;

    // Offered: the free one only
    app.get(format!("/playlists/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals(
            "form.tabs.1.sections.0.fields.0.input.options",
            json!([
                {"value": free.to_string(), "label": "Free", "description": null, "icon": null}
            ]),
        );

    // Another playlist's or user's auth isn't taken
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"assigned_auth_ids": [free.to_string(), used.to_string(), bobs.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(assigned_to(news).await?, [free]);
    assert_eq!(assigned_to(sports).await?, [used]);

    // Assigned shows as such, and an empty pick unassigns it
    app.get(format!("/playlists/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals(
            "form.tabs.1.sections.0.fields.0.input.options.0.label",
            "Free (currently assigned)",
        )
        .equals("form.values.assigned_auth_ids", json!([free.to_string()]));
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"assigned_auth_ids": []}))
        .await
        .assert_redirect();
    assert!(assigned_to(news).await?.is_empty());
    Ok(())
}

#[laravel::test]
async fn a_custom_default_password_is_url_safe_and_the_owners_only(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let news = playlist(&alice, "News", Values::new()).await?;
    playlist(
        &alice,
        "Sports",
        Values::new()
            .set("default_auth_mode", "custom")
            .set("default_auth_password", "taken123"),
    )
    .await?;

    for password in ["has space", "slash/es", "taken123"] {
        app.put(format!("/playlists/{news}"))
            .acting_as(&alice)
            .json(json!({"default_auth_mode": "custom", "default_auth_password": password}))
            .await
            .assert_invalid(&["default_auth_password"]);
    }
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"default_auth_mode": "nope"}))
        .await
        .assert_invalid(&["default_auth_mode"]);

    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"default_auth_mode": "custom", "default_auth_password": "secret123"}))
        .await
        .assert_redirect();
    let (mode, password, secret): (String, Option<String>, Option<String>) = db::table("playlists")
        .select(["default_auth_mode", "default_auth_password", "internal_auth_secret"])
        .filter(col("id").eq(news))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!((mode.as_str(), password.as_deref()), ("custom", Some("secret123")));
    // A new default login rotates the internal token
    let first = secret.expect("a token");
    assert_eq!(first.len(), 40);

    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"default_auth_mode": "uuid"}))
        .await
        .assert_redirect();
    let (secret,): (Option<String>,) = column("internal_auth_secret", news).await?;
    assert_ne!(secret.as_deref(), Some(first.as_str()));
    Ok(())
}

#[laravel::test]
async fn the_type_tab_saves_an_xtream_account(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let news = playlist(
        &alice,
        "News",
        Values::new().set(
            "xtream_config",
            json!({"url": "http://old.example.test", "server": "kept"}),
        ),
    )
    .await?;

    app.get(format!("/playlists/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.xtream", "0")
        .equals("form.values.xtream_url", "http://old.example.test")
        .equals("form.tabs.2.sections.1.visible_when.0.value", "1")
        .equals(
            "form.tabs.2.sections.0.fields.1.actions.0.url",
            format!("/playlists/{news}/test-xtream"),
        );

    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({
            "xtream": "1",
            "xtream_url": "http://provider.example.test/",
            "xtream_fallback_urls": ["http://backup.example.test"],
            "xtream_username": "viewer",
            "xtream_password": "secret",
            "xtream_output": "m3u8",
            "xtream_import_options": ["live", "vod"],
            "xtream_import_epg": false,
            "user_agent": "Agent/1.0",
            "disable_ssl_verification": true,
        }))
        .await
        .assert_redirect();

    let config: serde_json::Value = column("xtream_config", news).await?;
    // The config's other keys stay, and the URL loses its trailing slash
    assert_eq!(config["server"], "kept");
    assert_eq!(config["url"], "http://provider.example.test");
    assert_eq!(config["username"], "viewer");
    assert_eq!(config["output"], "m3u8");
    assert_eq!(config["import_options"], json!(["live", "vod"]));
    assert_eq!(config["import_epg"], false);
    assert!(column::<bool>("xtream", news).await?);
    assert!(column::<bool>("disable_ssl_verification", news).await?);
    assert_eq!(column::<String>("user_agent", news).await?, "Agent/1.0");
    let fallbacks: serde_json::Value = column("xtream_fallback_urls", news).await?;
    assert_eq!(fallbacks, json!(["http://backup.example.test"]));

    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({
            "xtream": "1",
            "xtream_url": "not a url",
            "xtream_fallback_urls": ["http://ok.example.test", "nope"],
            "xtream_output": "flv",
        }))
        .await
        .assert_invalid(&["xtream_url", "xtream_fallback_urls.1", "xtream_output"]);
    Ok(())
}

#[laravel::test]
async fn an_m3u_source_needs_an_allowed_url_or_a_file(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let news = playlist(
        &alice,
        "News",
        Values::new().set("url", "http://lists.example.test/a.m3u"),
    )
    .await?;

    // Neither a URL nor a file
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"xtream": "0", "url": null}))
        .await
        .assert_invalid(&["url"]);
    // A local path that isn't there
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"xtream": "0", "url": "/nowhere/list.m3u"}))
        .await
        .assert_invalid(&["url"]);

    // Only the allowed URLs, when Settings lists them
    db::table("settings")
        .filter(col("group").eq("general") & col("name").eq("allowed_urls"))
        .delete()
        .await?;
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "allowed_urls")
                    .set("payload", db::raw!(r#"'["http://lists.example.test/*"]'::json"#)),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"xtream": "0", "url": "http://elsewhere.example.test/b.m3u"}))
        .await
        .assert_invalid(&["url"]);
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"xtream": "0", "url": "http://LISTS.example.test/b.m3u"}))
        .await
        .assert_redirect();
    assert_eq!(column::<String>("url", news).await?, "http://LISTS.example.test/b.m3u");

    // A file in place of the URL, stored as Filament stores it
    app.post(format!("/playlists/{news}"))
        .acting_as(&alice)
        .attach(
            "uploads",
            laravel::http::client::Attachment::from_data(b"#EXTM3U\n".to_vec(), "list.m3u"),
        )
        .form([("_method", "PUT"), ("xtream", "0"), ("url", "")])
        .await
        .assert_redirect();
    let uploads: String = column("uploads", news).await?;
    let path: String = serde_json::from_str(&uploads)?;
    assert!(path.starts_with("playlist/"), "{path}");
    assert!(laravel::storage::disk("local")?.exists(&path).await?);
    laravel::storage::disk("local")?.delete(&path).await?;
    Ok(())
}

#[laravel::test]
async fn only_an_admin_enters_a_local_path(app: Application) -> laravel::Result<()> {
    let file = std::env::temp_dir().join(format!("{}.m3u", laravel::str::uuid()));
    std::fs::write(&file, "#EXTM3U\n")?;
    let path = file.display().to_string();
    let alice = user("alice@example.com").await?;
    let news = playlist(
        &alice,
        "News",
        Values::new().set("url", "http://lists.example.test/a.m3u"),
    )
    .await?;

    // A path reads a file on the server, which only an admin may point a source at
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"xtream": "0", "url": path}))
        .await
        .assert_invalid(&["url"]);
    assert_eq!(column::<String>("url", news).await?, "http://lists.example.test/a.m3u");

    db::table("users")
        .filter(col("id").eq(alice.id))
        .update(Values::new().set("is_admin", true))
        .await?;
    let admin = User::query().find(alice.id).await?.or_abort(404)?;
    app.put(format!("/playlists/{news}"))
        .acting_as(&admin)
        .json(json!({"xtream": "0", "url": path}))
        .await
        .assert_redirect();
    assert_eq!(column::<String>("url", news).await?, path);

    std::fs::remove_file(file)?;
    Ok(())
}

/// The edit page a test's redirect goes back to, with the toast it flashed.
async fn toast_after(
    app: &Application,
    user: &User,
    playlist_id: i64,
    response: &laravel::testing::TestResponse,
) -> laravel::inertia::AssertablePage {
    response.assert_redirect();
    app.get(format!("/playlists/{playlist_id}/edit"))
        .acting_as(user)
        .with_cookies_from(response)
        .await
        .assert_ok()
        .assert_inertia()
}

/// GHSA-qx63-c4gw-jr24's other requests: a test sent the server to any address typed.
#[laravel::test]
async fn a_users_connection_tests_reach_only_public_allowed_addresses(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let news = playlist(
        &alice,
        "News",
        Values::new().set("xtream_config", json!({"username": "viewer", "password": "secret"})),
    )
    .await?;
    let http = laravel::http::client::fake().with("*", json!({"user_info": {"status": "Active"}}));
    let test = async |url: &str| {
        app.post(format!("/playlists/{news}/test-xtream"))
            .acting_as(&alice)
            .from(&format!("/playlists/{news}/edit"))
            .json(json!({"xtream_url": url, "xtream_username": "viewer", "xtream_password": "secret"}))
            .await
    };

    let response = test("http://127.0.0.1:6379/any?path=").await;
    toast_after(&app, &alice, news, &response)
        .await
        .flash("toast.message", "Connection Failed")
        .flash(
            "toast.description",
            "URL host 127.0.0.1 resolves to a private/reserved IP. Only an admin's sources may use private addresses, unless an admin allows them for everyone in Settings > General.",
        );
    http.assert_sent_count(0);

    db::table("users")
        .filter(col("id").eq(alice.id))
        .update(Values::new().set("is_admin", true))
        .await?;
    let response = test("http://192.168.1.20:8080").await;
    toast_after(&app, &alice, news, &response)
        .await
        .flash("toast.message", "Connection Successful");
    http.assert_sent_count(1);

    db::table("settings")
        .filter(col("group").eq("general") & col("name").eq("allowed_urls"))
        .delete()
        .await?;
    db::table("settings")
        .insert(
            Values::new()
                .set("group", "general")
                .set("name", "allowed_urls")
                .set("payload", json!(["http://lists.example.test*"])),
        )
        .await?;
    for url in ["http://203.0.113.10", "HTTP://203.0.113.10"] {
        let response = test(url).await;
        toast_after(&app, &alice, news, &response).await.flash(
            "toast.description",
            "URL is not an allowed domain. Please enter a URL from an allowed domains list.",
        );
    }
    http.assert_sent_count(1);
    Ok(())
}

#[laravel::test]
async fn connection_tests_tell_the_accounts_details(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let news = playlist(
        &alice,
        "News",
        Values::new().set("xtream_config", json!({"username": "viewer", "password": "secret"})),
    )
    .await?;
    let http = laravel::http::client::fake().with(
        "player_api.php*",
        json!({
            "user_info": {"status": "Active", "max_connections": "2", "active_cons": 1, "exp_date": null},
            "server_info": {"url": "provider.example.test", "time_now": "2026-12-10 08:00:00"},
        }),
    );

    let response = app
        .post(format!("/playlists/{news}/test-xtream"))
        .acting_as(&alice)
        .from(&format!("/playlists/{news}/edit"))
        .json(json!({"xtream_url": "http://203.0.113.10"}))
        .await;
    toast_after(&app, &alice, news, &response)
        .await
        .flash("toast.type", "warning")
        .flash("toast.message", "Missing Credentials");
    http.assert_sent_count(0);

    let response = app
        .post(format!("/playlists/{news}/test-xtream"))
        .acting_as(&alice)
        .from(&format!("/playlists/{news}/edit"))
        .json(json!({
            "xtream_url": "http://203.0.113.10",
            "xtream_username": "viewer",
            "xtream_password": "secret",
        }))
        .await;
    toast_after(&app, &alice, news, &response)
        .await
        .flash("toast.type", "success")
        .flash("toast.message", "Connection Successful")
        .flash("toast.persistent", true)
        .flash(
            "toast.description",
            "Status: Active\nMax Connections: 2\nActive Connections: 1\nExpires: Never\nServer: provider.example.test\nServer Time: 2026-12-10 08:00:00",
        );

    // A failover URL uses the saved credentials
    let response = app
        .post(format!("/playlists/{news}/test-fallback-url"))
        .acting_as(&alice)
        .from(&format!("/playlists/{news}/edit"))
        .json(json!({"value": "http://203.0.113.11"}))
        .await;
    toast_after(&app, &alice, news, &response)
        .await
        .flash("toast.message", "Connection Successful");
    http.assert_sent_count(2);

    app.post(format!("/playlists/{news}/test-fallback-url"))
        .acting_as(&bob)
        .json(json!({"value": "http://203.0.113.11"}))
        .await
        .assert_not_found();
    Ok(())
}

/// A profile of the playlist: `(name, username, password, max_streams, is_primary)`.
async fn profiles_of(playlist_id: i64) -> laravel::Result<Vec<(Option<String>, String, String, i32, bool)>> {
    db::table("playlist_profiles")
        .select(["name", "username", "password", "max_streams", "is_primary"])
        .filter(col("playlist_id").eq(playlist_id))
        .order_by(col("id").asc())
        .get()
        .await
}

async fn profile(user: &User, playlist_id: i64, name: &str, password: &str) -> laravel::Result<i64> {
    db::table("playlist_profiles")
        .insert_get_id(
            Values::new()
                .set("playlist_id", playlist_id)
                .set("user_id", user.id)
                .set("name", name)
                .set("username", name.to_lowercase())
                .set("password", password)
                .set("priority", 1),
            "id",
        )
        .await
}

#[laravel::test]
async fn m3u_provider_profiles_save_from_the_form(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let news = playlist(
        &alice,
        "News",
        Values::new().set("url", "http://host.test/get.php?username=main&password=pw&type=m3u"),
    )
    .await?;
    let kept = profile(&alice, news, "Kept", "stored").await?;
    profile(&alice, news, "Dropped", "gone").await?;

    app.get(format!("/playlists/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        // Without proxy access, Redirect is the only mode
        .equals("form.values.profiles_redirect", true)
        .equals("form.values.additional_profiles.0.password", "stored")
        .equals("form.tabs.2.sections.4.label", "Provider Profiles")
        .equals("form.tabs.2.sections.5.label", "Redirect Mode")
        .equals("form.tabs.2.sections.7.fields.0.input.type", "repeater")
        .satisfies("form.tabs.2.sections.6.fields.1.input.description", |text: String| {
            text.starts_with("Username: main (Profile will be created")
        });

    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({
            "profiles_enabled": true,
            "profiles_redirect": false,
            "profiles_redirect_hold_seconds": 600,
            "primary_profile_max_streams": 3,
            "additional_profiles": [
                {"id": kept, "name": "Kept", "username": "kept", "password": "", "max_streams": 2, "priority": 1, "enabled": true},
                {"name": "Pasted", "url": "http://other.test/backup/secret/playlist.m3u8", "username": "", "password": "", "max_streams": 1, "priority": 2, "enabled": false},
            ],
        }))
        .await
        .assert_redirect();

    assert!(column::<bool>("profiles_enabled", news).await?);
    // Forced on, and the proxy follows it
    assert!(column::<bool>("profiles_redirect", news).await?);
    assert!(!column::<bool>("enable_proxy", news).await?);
    assert_eq!(column::<i32>("profiles_redirect_hold_seconds", news).await?, 600);
    assert_eq!(
        profiles_of(news).await?,
        vec![
            (Some("Kept".into()), "kept".into(), "stored".into(), 2, false),
            (Some("Pasted".into()), "backup".into(), "secret".into(), 1, false),
            (Some("Primary Account".into()), "main".into(), "pw".into(), 3, true),
        ]
    );
    let pasted_url: String = db::table("playlist_profiles")
        .filter(col("name").eq("Pasted"))
        .value("url")
        .await?
        .or_abort(404)?;
    assert_eq!(pasted_url, "http://other.test");

    // An account needs its credentials unless its M3U URL carries them
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({
            "profiles_enabled": true,
            "additional_profiles": [{"name": "Bare", "url": "http://other.test", "username": "", "password": ""}],
        }))
        .await
        .assert_invalid(&["additional_profiles.0.username"]);
    Ok(())
}

#[laravel::test]
async fn profile_tests_report_and_fill_the_accounts_limit(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let news = playlist(
        &alice,
        "News",
        Values::new().set("xtream", true).set(
            "xtream_config",
            json!({"url": "http://203.0.113.10", "username": "main", "password": "pw"}),
        ),
    )
    .await?;
    let primary: i64 = db::table("playlist_profiles")
        .insert_get_id(
            Values::new()
                .set("playlist_id", news)
                .set("user_id", alice.id)
                .set("name", "Primary Account")
                .set("username", "main")
                .set("password", "pw")
                .set("is_primary", true),
            "id",
        )
        .await?;
    let saved = profile(&alice, news, "Backup", "stored").await?;
    let _http = laravel::http::client::fake().with(
        "player_api.php*",
        json!({"user_info": {"status": "Active", "max_connections": "4", "active_cons": "1", "exp_date": null}}),
    );

    let response = app
        .post(format!("/playlists/{news}/test-primary-profile"))
        .acting_as(&alice)
        .json(json!({}))
        .await;
    toast_after(&app, &alice, news, &response)
        .await
        .flash("toast.message", "Primary Account Valid ✓")
        .flash("toast.description", "Status: Active | Max Connections: 4 | Active: 1");
    let max: i32 = db::table("playlist_profiles")
        .filter(col("id").eq(primary))
        .value("max_streams")
        .await?
        .or_abort(404)?;
    assert_eq!(max, 4);

    // A saved card's blank password is its stored one, and its limit fills the card
    let response = app
        .post(format!("/playlists/{news}/test-profile"))
        .acting_as(&alice)
        .json(json!({"index": 0, "value": {"id": saved, "username": "backup", "password": "", "max_streams": 1}}))
        .await;
    toast_after(&app, &alice, news, &response)
        .await
        .flash("toast.message", "Profile Valid ✓")
        .flash("form_state", json!({"additional_profiles.0.max_streams": 4}));

    let response = app
        .post(format!("/playlists/{news}/test-profile"))
        .acting_as(&alice)
        .json(json!({"index": 1, "value": {"username": "new", "password": ""}}))
        .await;
    toast_after(&app, &alice, news, &response)
        .await
        .flash("toast.message", "Missing Credentials");
    Ok(())
}

#[laravel::test]
async fn the_processing_tab_saves_import_preferences_and_columns(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<RunFollowUps>();
    let alice = user("alice@example.com").await?;
    let news = playlist(
        &alice,
        "News",
        Values::new().set(
            "import_prefs",
            json!({"preprocess": true, "selected_groups": ["Sports"], "auto_include_new_live": true}),
        ),
    )
    .await?;
    for name in ["Sports", "News"] {
        db::table("source_groups")
            .insert(
                Values::new()
                    .set("name", name)
                    .set("playlist_id", news)
                    .set("type", "live"),
            )
            .await?;
    }
    db::table("groups")
        .insert(
            Values::new()
                .set("name", "Sport")
                .set("name_internal", "Sports")
                .set("type", "live")
                .set("user_id", alice.id)
                .set("playlist_id", news),
        )
        .await?;

    // The picker pages the provider's groups from a table, names the picked ones with their custom
    // name, and the default options for new channels show on while unset, as the importer reads them
    app.get(format!("/playlists/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.tabs.4.name", "processing")
        .equals("form.values.preprocess", true)
        .equals("form.values.selected_groups", json!(["Sports"]))
        .equals("form.values.channel_default_mapping_enabled", true)
        .equals("form.values.probe_timeout", 15)
        .equals("form.tabs.4.sections.0.fields.3.input.type", "table_select")
        // Boxed with the prefixes, inside Source Processing
        .equals("form.tabs.4.sections.0.fields.3.fieldset.label", "Live groups")
        .equals("form.tabs.4.sections.0.fields.4.fieldset.label", "Live groups")
        .equals("form.tabs.4.sections.0.fields.2.fieldset", json!(null))
        .equals(
            "form.tabs.4.sections.0.fields.3.input.url",
            format!("/playlists/{news}/source-groups/live"),
        )
        .equals(
            "form.tabs.4.sections.0.fields.3.input.labels",
            json!({"Sports": "Sport (provider: Sports)"}),
        );

    // The table: searched by the provider's or the custom name, sorted, filtered by the picks
    let page = |body: serde_json::Value| {
        app.post(format!("/playlists/{news}/source-groups/live"))
            .acting_as(&alice)
            .json(body)
    };
    let all = page(json!({})).await;
    all.assert_ok();
    assert_eq!(all.json()["total"], 2);
    assert_eq!(all.json()["rows"][0]["value"], "News");
    assert_eq!(all.json()["rows"][1]["cells"]["name"], "Sport (provider: Sports)");
    let renamed = page(json!({"search": "sport"})).await;
    assert_eq!(renamed.json()["total"], 1);
    let descending = page(json!({"sort": "name", "descending": true, "per_page": 15})).await;
    assert_eq!(descending.json()["rows"][0]["value"], "Sports");
    let picked = page(json!({"picked": ["Sports"], "show": "only"})).await;
    assert_eq!(picked.json()["rows"].as_array().map(Vec::len), Some(1));
    assert_eq!(picked.json()["rows"][0]["value"], "Sports");
    let unpicked = page(json!({"picked": ["Sports"], "show": "not"})).await;
    assert_eq!(unpicked.json()["rows"][0]["value"], "News");
    let second = page(json!({"page": 2})).await;
    assert_eq!(second.json()["rows"], json!([]));
    app.post(format!("/playlists/{news}/source-groups/other"))
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_not_found();
    // Someone else's source has none to show
    let bob = user("bob@example.com").await?;
    app.post(format!("/playlists/{news}/source-groups/live"))
        .acting_as(&bob)
        .json(json!({}))
        .await
        .assert_not_found();

    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({
            "use_regex": true,
            "selected_groups": ["News", "Sports", "News"],
            "included_group_prefixes": ["^US", "(broken"],
        }))
        .await
        .assert_invalid(&["included_group_prefixes"]);

    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({
            "use_regex": true,
            "selected_groups": ["News", "Sports", "News"],
            "included_group_prefixes": ["^US"],
            "ignored_file_types": [".mkv"],
            "channel_default_probe_enabled": false,
            "auto_probe_vod_streams": true,
            "auto_probe_vod_streams_failure_threshold": 50,
            "auto_probe_series_scope": "season",
            "probe_timeout": 30,
            "include_series_in_m3u": true,
            "prefer_media_server_sources": true,
        }))
        .await
        .assert_redirect();

    let prefs: serde_json::Value = column("import_prefs", news).await?;
    // Keys the tab doesn't edit stay, and a selection holds each name once
    assert_eq!(prefs["auto_include_new_live"], true);
    assert_eq!(prefs["preprocess"], true);
    assert_eq!(prefs["use_regex"], true);
    assert_eq!(prefs["selected_groups"], json!(["News", "Sports"]));
    assert_eq!(prefs["included_group_prefixes"], json!(["^US"]));
    assert_eq!(prefs["ignored_file_types"], json!([".mkv"]));
    assert_eq!(prefs["channel_default_probe_enabled"], false);
    assert!(column::<bool>("auto_probe_vod_streams", news).await?);
    assert_eq!(
        column::<i16>("auto_probe_vod_streams_failure_threshold", news).await?,
        50
    );
    assert_eq!(column::<String>("auto_probe_series_scope", news).await?, "season");
    assert_eq!(column::<i16>("probe_timeout", news).await?, 30);
    assert_eq!(column::<Option<bool>>("include_series_in_m3u", news).await?, Some(true));
    // Turning media server sources on matches the source's content
    queue.assert_pushed_where::<RunFollowUps>(
        |job| matches!(job.steps.as_slice(), [FollowUp::MatchSources { playlist_id }] if *playlist_id == news),
    );

    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"probe_timeout": 2, "auto_probe_series_scope": "episode"}))
        .await
        .assert_invalid(&["probe_timeout", "auto_probe_series_scope"]);
    Ok(())
}

#[laravel::test]
async fn the_processing_tab_saves_its_rules_in_order(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    // The panel stored a repeater keyed by its items' UUIDs
    let news = playlist(
        &alice,
        "News",
        Values::new().set(
            "find_replace_rules",
            json!({"9f1c": {"enabled": true, "name": "Strip prefix", "target": "channels", "column": "title", "use_regex": true, "find_replace": "^US: ", "replace_with": null}}),
        ),
    )
    .await?;

    app.get(format!("/playlists/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.find_replace_rules.0.name", "Strip prefix")
        .equals("form.values.sort_alpha_config", json!([]));

    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({
            "url_find_replace_rules": [
                {"enabled": true, "name": "", "use_regex": true, "find": "(broken", "replace_with": ""},
            ],
            "channel_enable_rules": [
                {"enabled": true, "name": "Idle", "target": "radio", "column": "title", "action": "disable", "pattern": "NO EVENT"},
            ],
        }))
        .await
        .assert_invalid(&[
            "url_find_replace_rules.0.name",
            "url_find_replace_rules.0.find",
            "channel_enable_rules.0.target",
        ]);

    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({
            "url_find_replace_rules": [
                {"enabled": false, "name": "Fix port", "use_regex": true, "find": "^https://(.*):80/", "replace_with": "http://$1/"},
            ],
            "find_replace_rules": [
                {"enabled": true, "name": "Second", "target": "groups", "column": "name", "use_regex": false, "find_replace": "HD", "replace_with": ""},
                {"enabled": true, "name": "Strip prefix", "target": "channels", "column": "title", "use_regex": true, "find_replace": "^US: ", "replace_with": null},
            ],
            "channel_enable_rules": [
                {"enabled": true, "name": "Idle", "target": "channels", "column": "title", "action": "disable", "pattern": "NO EVENT"},
            ],
            "sort_alpha_config": [
                {"enabled": true, "target": "series_categories", "group": ["all"], "column": "release_date", "sort": "DESC"},
            ],
        }))
        .await
        .assert_redirect();

    let rules: serde_json::Value = column("find_replace_rules", news).await?;
    // Saved as a list, in the form's order, an empty replacement as null
    assert_eq!(rules[0]["name"], "Second");
    assert_eq!(rules[0]["replace_with"], serde_json::Value::Null);
    assert_eq!(rules[1]["name"], "Strip prefix");
    let url_rules: serde_json::Value = column("url_find_replace_rules", news).await?;
    assert_eq!(url_rules[0]["enabled"], false);
    assert_eq!(url_rules[0]["replace_with"], "http://$1/");
    let enable_rules: serde_json::Value = column("channel_enable_rules", news).await?;
    assert_eq!(enable_rules[0]["pattern"], "NO EVENT");
    let sorts: serde_json::Value = column("sort_alpha_config", news).await?;
    assert_eq!(sorts[0]["group"], json!(["all"]));
    assert_eq!(sorts[0]["sort"], "DESC");
    Ok(())
}

#[laravel::test]
async fn auto_merge_settings_save_into_their_config(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let news = playlist(
        &alice,
        "News",
        Values::new().set(
            "auto_merge_config",
            json!({"failover_playlists": [{"playlist_failover_id": "7"}], "priority_attributes": [{"attribute": "codec"}], "legacy": "kept"}),
        ),
    )
    .await?;
    let backup = playlist(&alice, "Backup", Values::new()).await?;
    let other = playlist(&bob, "Other", Values::new()).await?;
    let sports: i64 = db::table("groups")
        .insert_get_id(
            Values::new()
                .set("name", "Sports")
                .set("type", "live")
                .set("user_id", alice.id)
                .set("playlist_id", backup),
            "id",
        )
        .await?;

    // The simple repeaters' items show as cards, and unset settings at their defaults
    app.get(format!("/playlists/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.failover_playlists", json!([{"playlist_failover_id": "7"}]))
        .equals("form.values.priority_attributes", json!([{"attribute": "codec"}]))
        .equals("form.values.new_channels_only", true)
        .equals("form.values.merge_key", "stream_id")
        .equals("form.values.preferred_playlist_id", "");

    // Only the user's own playlists, each once
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({
            "preferred_playlist_id": other.to_string(),
            "failover_playlists": [
                {"playlist_failover_id": backup.to_string()},
                {"playlist_failover_id": backup.to_string()},
            ],
        }))
        .await
        .assert_invalid(&["preferred_playlist_id"]);
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({
            "failover_playlists": [
                {"playlist_failover_id": backup.to_string()},
                {"playlist_failover_id": backup.to_string()},
            ],
        }))
        .await
        .assert_invalid(&["failover_playlists.1.playlist_failover_id"]);

    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({
            "auto_merge_channels_enabled": true,
            "auto_merge_deactivate_failover": true,
            "merge_vod": true,
            "merge_key": "tmdb_id",
            "preferred_playlist_id": backup.to_string(),
            "failover_playlists": [{"playlist_failover_id": backup.to_string()}],
            "prefer_codec": "",
            "regex_patterns": ["/^BBC One$/i"],
            "group_priorities": [{"group_id": sports.to_string(), "weight": 250}],
            "priority_attributes": [{"attribute": "group_priority"}, {"attribute": "codec"}],
            "fallback_alias_rules": [{"label": "BBC", "aliases": ["BBC One", "BBC1"]}],
        }))
        .await
        .assert_redirect();

    let config: serde_json::Value = column("auto_merge_config", news).await?;
    assert_eq!(config["legacy"], "kept");
    assert_eq!(config["merge_vod"], true);
    assert_eq!(config["merge_key"], "tmdb_id");
    assert_eq!(config["preferred_playlist_id"], backup);
    assert_eq!(config["failover_playlists"], json!([backup]));
    assert_eq!(config["prefer_codec"], serde_json::Value::Null);
    assert_eq!(config["group_priorities"], json!([{"group_id": sports, "weight": 250}]));
    assert_eq!(config["priority_attributes"], json!(["group_priority", "codec"]));
    assert_eq!(config["fallback_alias_rules"][0]["aliases"], json!(["BBC One", "BBC1"]));
    assert!(column::<bool>("auto_merge_channels_enabled", news).await?);
    assert!(column::<bool>("auto_merge_deactivate_failover", news).await?);
    Ok(())
}

#[laravel::test]
async fn auto_add_rules_save_and_search_the_sources_channels(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let news = playlist(&alice, "News", Values::new()).await?;
    let custom = |user: &User, name: &str| {
        db::table("custom_playlists").insert_get_id(
            Values::new()
                .set("name", name)
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user.id),
            "id",
        )
    };
    let favorites: i64 = custom(&alice, "Favorites").await?;
    let theirs: i64 = custom(&bob, "Theirs").await?;
    let sports: i64 = db::table("groups")
        .insert_get_id(
            Values::new()
                .set("name", "Sports")
                .set("type", "live")
                .set("user_id", alice.id)
                .set("playlist_id", news),
            "id",
        )
        .await?;
    for (title, group) in [("ESPN", Some(sports)), ("ESPN 2", None)] {
        db::table("channels")
            .insert(
                Values::new()
                    .set("title", title)
                    .set("name", title)
                    .set("user_id", alice.id)
                    .set("playlist_id", news)
                    .set("group_id", group)
                    .set("is_vod", false)
                    .set("enabled", true),
            )
            .await?;
    }

    // The channel picker finds the rule's groups' channels only
    let found = app
        .get(format!(
            "/playlists/{news}/auto-add-channels?search=espn&groups[]={sports}"
        ))
        .acting_as(&alice)
        .await
        .assert_ok()
        .json();
    assert_eq!(found.as_array().map(Vec::len), Some(1));
    assert_eq!(found[0]["label"], "ESPN");
    let espn = found[0]["value"].as_str().unwrap_or_default().to_owned();

    let rule = |custom_playlist: i64, groups: serde_json::Value, mode: &str| {
        json!({
            "enabled": true, "type": "live_groups", "group_filter": "selected", "groups": groups,
            "custom_playlist_id": custom_playlist.to_string(), "channels": [espn], "channel_name_patterns": ["^ESPN"],
            "sync_mode": "add_only", "mode": mode, "category": "", "new_category": "",
        })
    };
    // A rule's declared fields first: its groups, and the group its assignment selects
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"auto_sync_to_custom_config": [
            rule(favorites, json!([sports.to_string()]), "original"),
            rule(favorites, json!([]), "select"),
        ]}))
        .await
        .assert_invalid(&[
            "auto_sync_to_custom_config.1.groups",
            "auto_sync_to_custom_config.1.category",
        ]);
    // Then the custom playlist, which must be the user's
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"auto_sync_to_custom_config": [rule(theirs, json!([sports.to_string()]), "original")]}))
        .await
        .assert_invalid(&["auto_sync_to_custom_config.0.custom_playlist_id"]);

    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"auto_sync_to_custom_config": [rule(favorites, json!([sports.to_string()]), "original")]}))
        .await
        .assert_redirect();
    let rules: serde_json::Value = column("auto_sync_to_custom_config", news).await?;
    assert_eq!(rules[0]["custom_playlist_id"], favorites);
    assert_eq!(rules[0]["groups"], json!([sports]));
    assert_eq!(rules[0]["channels"], json!([espn.parse::<i64>().unwrap_or_default()]));
    assert_eq!(rules[0]["sync_mode"], "add_only");
    assert_eq!(rules[0]["category"], serde_json::Value::Null);

    // The picked channel shows by name on the form
    app.get(format!("/playlists/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals(
            "form.values.auto_sync_to_custom_config.0.groups",
            json!([sports.to_string()]),
        )
        .equals("form.tabs.4.sections.12.label", "Auto-Add to Custom Playlist")
        .equals(
            "form.tabs.4.sections.12.fields.0.input.fields.4.input.labels",
            json!({ (espn.clone()): "ESPN" }),
        );
    Ok(())
}

#[laravel::test]
async fn dynamic_group_rules_save_with_their_tmdb_params(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<RefreshDynamicGroups>();
    let alice = user("alice@example.com").await?;
    let news = playlist(&alice, "News", Values::new()).await?;
    let rule = |kind: &str, source: &str, name: &str| {
        json!({
            "enabled": true, "type": kind, "source": source, "name": name,
            "genre_id": "", "network_id": "213", "provider_id": "", "region": "",
            "time_window": "day", "pages": "5",
            "cache_enabled": true, "cache_never_expire": false, "cache_keep_days": 7, "cache_max_items": 10,
        })
    };

    // A missing genre is refused by the rule's declared fields
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"dynamic_groups_config": [rule("series", "top_genre", "Top")]}))
        .await
        .assert_invalid(&["dynamic_groups_config.0.genre_id"]);
    // Then a source of the other content type and a repeated name
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"dynamic_groups_config": [
            rule("vod", "tmdb_network", "Networks"),
            rule("vod", "trending", "Trending Now"),
            rule("vod", "trending", " Trending Now "),
        ]}))
        .await
        .assert_invalid(&[
            "dynamic_groups_config.0.source",
            "dynamic_groups_config.1.name",
            "dynamic_groups_config.2.name",
        ]);

    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({
            "reclassify_vod_groups_to_tmdb_genres": true,
            "dynamic_groups_config": [rule("series", "tmdb_network", "Netflix"), rule("vod", "trending", "Trending Now")],
        }))
        .await
        .assert_redirect();
    let rules: serde_json::Value = column("dynamic_groups_config", news).await?;
    // Only the params its source shows
    assert_eq!(rules[0]["tmdb_params"], json!({"network_id": 213, "pages": 5}));
    assert_eq!(rules[1]["tmdb_params"], json!({"time_window": "day", "pages": 5}));
    assert_eq!(rules[1]["name"], "Trending Now");
    assert!(column::<bool>("reclassify_vod_groups_to_tmdb_genres", news).await?);

    // The card edits the params as its own fields; without a TMDB key there are no genres
    app.get(format!("/playlists/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.tabs.4.sections.1.label", "Dynamic Groups (TMDB)")
        .equals("form.values.dynamic_groups_config.0.network_id", "213")
        .equals("form.values.dynamic_groups_config.1.time_window", "day");
    let genres = app
        .get(format!("/playlists/{news}/dynamic-groups/genres?type=series"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .json();
    assert_eq!(genres, json!([]));
    Ok(())
}

#[laravel::test]
async fn the_output_tab_saves_its_options(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let news = playlist(
        &alice,
        "News",
        Values::new().set("xtream_status", json!({"server_info": {"timezone": "Europe/Berlin"}})),
    )
    .await?;
    let profile = |owner: &User, name: &str| {
        db::table("stream_profiles").insert_get_id(Values::new().set("name", name).set("user_id", owner.id), "id")
    };
    let mine: i64 = profile(&alice, "Mine").await?;
    let theirs: i64 = profile(&bob, "Theirs").await?;

    // No start while numbering is on is refused, then another user's profile
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"auto_channel_increment": true, "channel_start": null}))
        .await
        .assert_invalid(&["channel_start"]);
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"stream_profile_id": theirs.to_string()}))
        .await
        .assert_invalid(&["stream_profile_id"]);

    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({
            "hdhr_enabled": false,
            "auto_channel_increment": true,
            "channel_start": 100,
            "streams": 4,
            "server_timezone": "",
            "stream_profile_id": mine.to_string(),
            "vod_stream_profile_id": "",
            "custom_headers": [{"header": "Authorization", "value": "Bearer abc"}],
            "cache_retention_mode": "",
            "dummy_epg": true,
            "id_channel_by": "channel_id",
            "dummy_epg_length": 60,
            "dummy_epg_days": 7,
            "dummy_epg_fallback_order": [{"method": "name"}, {"method": "number"}],
            // Not drawn without proxy access, so not saved
            "enable_proxy": true,
        }))
        .await
        .assert_redirect();
    assert!(!column::<bool>("hdhr_enabled", news).await?);
    assert_eq!(column::<i32>("channel_start", news).await?, 100);
    assert_eq!(column::<i32>("streams", news).await?, 4);
    assert_eq!(column::<Option<i64>>("stream_profile_id", news).await?, Some(mine));
    assert_eq!(column::<Option<String>>("server_timezone", news).await?, None);
    assert_eq!(
        column::<serde_json::Value>("custom_headers", news).await?,
        json!([{"header": "Authorization", "value": "Bearer abc"}])
    );
    assert_eq!(column::<String>("id_channel_by", news).await?, "channel_id");
    assert_eq!(
        column::<Option<String>>("dummy_epg_length", news).await?.as_deref(),
        Some("60")
    );
    assert_eq!(
        column::<serde_json::Value>("dummy_epg_fallback_order", news).await?,
        json!([{"method": "name"}, {"method": "number"}])
    );
    assert!(!column::<bool>("enable_proxy", news).await?);

    // The provider's timezone fills the field
    let response = app
        .post(format!("/playlists/{news}/provider-timezone"))
        .acting_as(&alice)
        .from(&format!("/playlists/{news}/edit"))
        .await;
    toast_after(&app, &alice, news, &response)
        .await
        .flash("toast.message", "Current Provider Timezone")
        .flash("form_state.server_timezone", "Europe/Berlin");

    app.get(format!("/playlists/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.tabs.5.label", "Output")
        .equals("form.values.stream_profile_id", mine.to_string())
        .equals("form.values.dummy_epg_length", 60);
    Ok(())
}

#[laravel::test]
async fn the_dvr_requests_and_aiostreams_tabs_save_their_settings(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    db::table("users")
        .filter(col("id").eq(alice.id))
        .update(Values::new().set("permissions", json!(["use_dvr", "use_proxy", "use_integrations"])))
        .await?;
    let alice = User::query()
        .filter(col("id").eq(alice.id))
        .first()
        .await?
        .or_abort(404)?;
    let bob = user("bob@example.com").await?;
    let news = playlist(&alice, "News", Values::new()).await?;
    let integration = |owner: &User, name: &str, enabled: bool| {
        db::table("media_server_integrations").insert_get_id(
            Values::new()
                .set("name", name)
                .set("type", "aiostreams")
                .set("enabled", enabled)
                .set("user_id", owner.id),
            "id",
        )
    };
    let catalog: i64 = integration(&alice, "Catalog", true).await?;
    let off: i64 = integration(&alice, "Off", false).await?;
    let theirs: i64 = integration(&bob, "Theirs", true).await?;

    app.get(format!("/playlists/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.tabs.6.label", "DVR")
        .equals("form.tabs.7.label", "Requests")
        .equals("form.tabs.8.label", "AIOStreams")
        .equals("form.values.dvr_default_end_late_seconds_amount", 1)
        .equals("form.values.dvr_default_end_late_seconds_unit", "min");

    // A padding over 10 minutes, and an integration not offered, are refused
    for (picked, field) in [
        (off, "aiostreams_integration_id"),
        (theirs, "aiostreams_integration_id"),
    ] {
        app.put(format!("/playlists/{news}"))
            .acting_as(&alice)
            .json(json!({"aiostreams_integration_id": picked.to_string(), "dvr_default_start_early_seconds_amount": 11, "dvr_default_start_early_seconds_unit": "min"}))
            .await
            .assert_invalid(&[field, "dvr_default_start_early_seconds_amount"]);
    }

    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({
            "dvr_enabled": true,
            "dvr_output_format": "mkv",
            "dvr_default_start_early_seconds_amount": 2,
            "dvr_default_start_early_seconds_unit": "min",
            "dvr_default_end_late_seconds_amount": null,
            "dvr_default_end_late_seconds_unit": "sec",
            "dvr_default_series_keep_last": null,
            "dvr_sports_dedup_days": 3,
            "request_enabled": true,
            "aiostreams_integration_id": catalog.to_string(),
        }))
        .await
        .assert_redirect();
    let dvr = db::table("dvr_settings")
        .select([
            "enabled",
            "dvr_output_format",
            "default_start_early_seconds",
            "default_end_late_seconds",
            "max_concurrent_recordings",
            "sports_dedup_days",
            "use_proxy",
        ])
        .filter(col("playlist_id").eq(news))
        .first::<(bool, String, i16, i16, i16, Option<i16>, bool)>()
        .await?;
    assert_eq!(dvr, Some((true, "mkv".to_owned(), 120, 60, 2, Some(3), true)));
    let requests = db::table("playlist_request_settings")
        .filter(col("playlist_id").eq(news))
        .value::<bool>("enabled")
        .await?;
    assert_eq!(requests, Some(true));
    assert_eq!(
        column::<Option<i64>>("aiostreams_integration_id", news).await?,
        Some(catalog)
    );

    // Turning DVR off keeps the rest (its fields aren't sent while hidden)
    app.put(format!("/playlists/{news}"))
        .acting_as(&alice)
        .json(json!({"dvr_enabled": false}))
        .await
        .assert_redirect();
    let kept = db::table("dvr_settings")
        .select(["enabled", "dvr_output_format", "default_start_early_seconds"])
        .filter(col("playlist_id").eq(news))
        .first::<(bool, String, i16)>()
        .await?;
    assert_eq!(kept, Some((false, "mkv".to_owned(), 120)));
    assert_eq!(db::table("dvr_settings").count().await?, 1);
    Ok(())
}

#[laravel::test]
async fn creating_a_source_saves_it_and_queues_its_first_import(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessPlaylistImport>();
    let admin = user("admin@example.com").await?;
    db::table("users")
        .filter(col("id").eq(admin.id))
        .update(Values::new().set("is_admin", true))
        .await?;
    let alice = user("alice@example.com").await?;
    let spare: i64 = db::table("playlist_auths")
        .insert_get_id(
            Values::new()
                .set("user_id", alice.id)
                .set("name", "Spare")
                .set("username", "spare")
                .set("password", "spare-pass"),
            "id",
        )
        .await?;

    // The form starts from the create defaults, with the Auth step after Type
    app.get("/playlists/create")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("sources/Edit")
        .equals("form.url", "/playlists")
        .equals("form.tabs.2.name", "auth")
        .equals("form.values.auth_option", "none")
        .equals("form.values.auto_sort", true)
        .equals("form.values.xtream_output", "ts");

    // A name and a new auth's fields are needed, and its credentials must be URL safe
    app.post("/playlists")
        .acting_as(&alice)
        .json(json!({"auth_option": "create", "auth_username": "has space"}))
        .await
        .assert_invalid(&["auth_username"]);
    app.post("/playlists")
        .acting_as(&alice)
        .json(json!({"name": "", "auth_option": "create", "auth_name": "", "auth_username": ""}))
        .await
        .assert_invalid(&["name", "auth_name", "auth_username", "auth_password"]);

    app.post("/playlists")
        .acting_as(&alice)
        .json(json!({
            "name": "News",
            "xtream": "1",
            "xtream_url": "http://provider.test/",
            "xtream_username": "user",
            "xtream_password": "pass",
            "xtream_output": "ts",
            "auth_option": "create",
            "auth_name": "Viewer",
            "auth_username": "viewer",
            "auth_password": "viewer-pass",
        }))
        .await
        .assert_redirect_to("/playlists");
    let (news,): (i64,) = db::table("playlists")
        .select(["id"])
        .filter(col("name").eq("News") & col("user_id").eq(alice.id))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(column::<String>("status", news).await?, "pending");
    assert_eq!(column::<String>("sync_interval", news).await?, "0 0 * * *");
    assert!(column::<bool>("auto_sort", news).await?);
    assert_eq!(column::<i32>("streams", news).await?, 0);
    let config = column::<serde_json::Value>("xtream_config", news).await?;
    assert_eq!(config["url"], "http://provider.test");
    let (auth,): (i64,) = db::table("playlist_auths")
        .select(["id"])
        .filter(col("name").eq("Viewer") & col("username").eq("viewer"))
        .first()
        .await?
        .or_abort(404)?;
    assert!(
        db::table("authenticatables")
            .filter(col("playlist_auth_id").eq(auth) & col("authenticatable_id").eq(news))
            .exists()
            .await?
    );
    assert!(
        db::table("sync_runs")
            .filter(col("playlist_id").eq(news))
            .exists()
            .await?
    );
    queue.assert_pushed_where::<ProcessPlaylistImport>(|job| {
        job.playlist_id == news && job.is_new && !job.force && job.sync_run_id.is_some()
    });
    // The admin's viewer, as the model's `created` hook adds it
    assert!(
        db::table("playlist_viewers")
            .filter(
                col("viewerable_type").eq("playlist")
                    & col("viewerable_id").eq(news)
                    & col("is_admin").eq(true)
                    & col("name").eq("admin@example.com")
            )
            .exists()
            .await?
    );

    // "Use Existing Auth" needs one picked, from those offered
    for picked in ["", "999999"] {
        app.post("/playlists")
            .acting_as(&alice)
            .json(json!({
                "name": "Unpicked",
                "xtream": "0",
                "url": "http://provider.test/list.m3u",
                "auth_option": "existing",
                "existing_auth_id": picked,
            }))
            .await
            .assert_invalid(&["existing_auth_id"]);
    }
    assert!(
        !db::table("playlists")
            .filter(col("name").eq("Unpicked"))
            .exists()
            .await?
    );
    // In the user's language (`lang/fr.json`), its label too
    db::table("users")
        .filter(col("id").eq(alice.id))
        .update(Values::new().set("locale", "fr"))
        .await?;
    let french = User::query()
        .filter(col("id").eq(alice.id))
        .first()
        .await?
        .or_abort(404)?;
    app.post("/playlists")
        .acting_as(&french)
        .json(json!({"name": "Unpicked", "xtream": "0", "url": "http://provider.test/list.m3u", "auth_option": "existing"}))
        .await
        .assert_invalid_messages(&[("existing_auth_id", "Le champ Sélectionnez l'authentification existante est obligatoire.")]);

    // An M3U source takes an existing unassigned auth
    app.post("/playlists")
        .acting_as(&alice)
        .json(json!({
            "name": "Movies",
            "xtream": "0",
            "url": "http://provider.test/list.m3u",
            "auth_option": "existing",
            "existing_auth_id": spare.to_string(),
        }))
        .await
        .assert_redirect_to("/playlists");
    let (movies,): (i64,) = db::table("playlists")
        .select(["id"])
        .filter(col("name").eq("Movies"))
        .first()
        .await?
        .or_abort(404)?;
    assert!(
        db::table("authenticatables")
            .filter(col("playlist_auth_id").eq(spare) & col("authenticatable_id").eq(movies))
            .exists()
            .await?
    );
    Ok(())
}

#[laravel::test]
async fn the_edit_page_has_the_sources_actions(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let news = playlist(&alice, "News", Values::new().set("status", "completed")).await?;
    let busy = playlist(
        &alice,
        "Busy",
        Values::new().set("processing", json!({"live_processing": true})),
    )
    .await?;

    app.get(format!("/playlists/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("actions.1.name", "actions")
        // A dialog of sections, as Filament's `ModalActionGroup`
        .equals("actions.1.modal", true)
        .equals("actions.1.children.0.name", "process")
        .equals("actions.1.children.0.section", "Processing")
        .equals("actions.1.children.0.url", format!("/playlists/{news}/process"))
        .equals("actions.1.children.0.disabled", false)
        // Only while processing, and the sync logs and runs stay on the list
        .satisfies("actions.1.children", |children: Vec<serde_json::Value>| {
            let names: Vec<&str> = children.iter().filter_map(|child| child["name"].as_str()).collect();
            !names.contains(&"reset_processing") && !names.contains(&"sync_runs") && names.contains(&"delete")
        });
    app.get(format!("/playlists/{busy}/edit"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("actions.1.children.0.disabled", true)
        .satisfies("actions.1.children", |children: Vec<serde_json::Value>| {
            children
                .iter()
                .any(|child| child["name"] == "reset_processing" && child["disabled"] == false)
        });

    // Deleting from its own page goes back to the list
    app.delete(format!("/playlists/{news}?to=index"))
        .acting_as(&alice)
        .from(&format!("/playlists/{news}/edit"))
        .await
        .assert_redirect_to("/playlists");
    Ok(())
}

#[laravel::test]
async fn copy_changes_queues_the_copy_onto_another_of_the_users_playlists(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<CopyAttributesToPlaylist>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let news = playlist(&alice, "News", Values::new()).await?;
    let backup = playlist(&alice, "Backup", Values::new()).await?;
    let theirs = playlist(&bob, "Theirs", Values::new()).await?;

    // Not itself, nor another user's; and the attributes to copy unless it's all of them
    for target in [news, theirs] {
        app.post(format!("/playlists/{news}/copy-changes"))
            .acting_as(&alice)
            .json(json!({"target_playlist_id": target.to_string(), "channel_match_attributes": ["url"], "all_attributes": true}))
            .await
            .assert_invalid(&["target_playlist_id"]);
    }
    app.post(format!("/playlists/{news}/copy-changes"))
        .acting_as(&alice)
        .json(
            json!({"target_playlist_id": backup.to_string(), "channel_match_attributes": [], "all_attributes": false}),
        )
        .await
        .assert_invalid(&["channel_match_attributes", "channel_attributes"]);

    app.post(format!("/playlists/{news}/copy-changes"))
        .acting_as(&alice)
        .json(json!({
            "target_playlist_id": backup.to_string(),
            "channel_match_attributes": ["name", "url"],
            "all_attributes": false,
            "channel_attributes": ["name", "enabled"],
            "create_missing_channels": true,
            "overwrite": true,
        }))
        .await
        .assert_redirect();
    queue.assert_pushed_where::<CopyAttributesToPlaylist>(|job| {
        job.options.source_id == news
            && job.options.target_id == backup
            && job.options.create_if_missing
            && job.options.match_attributes == ["name", "url"]
            && job
                .options
                .mapping
                .iter()
                .map(|entry| entry.source.as_str())
                .collect::<Vec<_>>()
                == ["name", "enabled"]
    });
    Ok(())
}

#[laravel::test]
async fn tmdb_fetches_need_a_key_and_queue_the_playlists_lookup(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<RunFollowUps>();
    let alice = user("alice@example.com").await?;
    let news = playlist(&alice, "News", Values::new().set("xtream", true)).await?;

    app.get(format!("/playlists/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .satisfies("actions.1.children", |children: Vec<serde_json::Value>| {
            let names: Vec<&str> = children.iter().filter_map(|child| child["name"].as_str()).collect();
            names.contains(&"fetch_tmdb_series")
                && names.contains(&"fetch_tmdb_vod")
                && !names.contains(&"create_merged_with_local_media")
        });

    // Nothing without a TMDB API key
    app.post(format!("/playlists/{news}/fetch-tmdb-vod"))
        .acting_as(&alice)
        .json(json!({"overwrite_existing": true}))
        .await
        .assert_redirect();
    queue.assert_nothing_pushed();

    db::table("settings")
        .filter(col("group").eq("general") & col("name").eq("tmdb_api_key"))
        .delete()
        .await?;
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "tmdb_api_key")
                    .set("payload", db::raw!("'\"a-key\"'::json")),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    app.post(format!("/playlists/{news}/fetch-tmdb-vod"))
        .acting_as(&alice)
        .json(json!({"overwrite_existing": true}))
        .await
        .assert_redirect();
    app.post(format!("/playlists/{news}/fetch-tmdb-series"))
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_redirect();
    queue.assert_pushed_where::<RunFollowUps>(|job| {
        matches!(job.steps.as_slice(), [FollowUp::TmdbLookup(lookup)]
            if lookup.scope.vod_playlist_id == Some(news)
                && lookup.scope.series_playlist_id.is_none()
                && lookup.overwrite_existing
                && lookup.user_id == Some(alice.id))
    });
    queue.assert_pushed_where::<RunFollowUps>(|job| {
        matches!(job.steps.as_slice(), [FollowUp::TmdbLookup(lookup)]
            if lookup.scope.series_playlist_id == Some(news) && !lookup.overwrite_existing)
    });
    Ok(())
}

#[laravel::test]
async fn a_source_merges_with_the_users_local_media_once(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let news = playlist(&alice, "News", Values::new().set("prefer_media_server_sources", true)).await?;
    let plain = playlist(&alice, "Plain", Values::new()).await?;

    // Not offered without media server sources preferred
    app.post(format!("/playlists/{plain}/merge-with-local-media"))
        .acting_as(&alice)
        .await
        .assert_not_found();
    app.get(format!("/playlists/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .satisfies("actions.1.children", |children: Vec<serde_json::Value>| {
            children
                .iter()
                .any(|child| child["name"] == "create_merged_with_local_media")
        });

    // No integration yet: nothing made
    app.post(format!("/playlists/{news}/merge-with-local-media"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    assert!(!db::table("merged_playlists").exists().await?);

    let library = playlist(&alice, "Jellyfin", Values::new().set("source_type", "jellyfin")).await?;
    db::table("media_server_integrations")
        .insert(
            Values::new()
                .set("name", "Jellyfin")
                .set("type", "jellyfin")
                .set("user_id", alice.id)
                .set("playlist_id", library),
        )
        .await?;
    app.post(format!("/playlists/{news}/merge-with-local-media"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    #[derive(db::FromRow)]
    struct Merged {
        id: i64,
        name: String,
        id_channel_by: String,
    }
    let merged: Vec<Merged> = db::table("merged_playlists")
        .select(["id", "name", "id_channel_by"])
        .get()
        .await?;
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].name, "News + Local Media");
    assert_eq!(merged[0].id_channel_by, "stream_id");
    let pivots: Vec<(i64, bool)> = db::table("merged_playlist_playlist")
        .select(["playlist_id", "only_unmatched"])
        .filter(col("merged_playlist_id").eq(merged[0].id))
        .order_by(col("playlist_id").asc())
        .get()
        .await?;
    assert_eq!(pivots, vec![(news, false), (library, true)]);

    // A second click finds it rather than making another
    app.post(format!("/playlists/{news}/merge-with-local-media"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    assert_eq!(db::table("merged_playlists").count().await?, 1);
    Ok(())
}

#[laravel::test]
async fn a_dynamic_group_rule_previews_what_it_matches(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let news = playlist(&alice, "News", Values::new()).await?;
    let preview = |query: &str| {
        app.get(format!("/playlists/{news}/dynamic-groups/preview?{query}"))
            .acting_as(&alice)
    };

    preview("name=Hot&source=popular")
        .await
        .assert_ok()
        .assert_json_path("heading", "Preview: Hot")
        .assert_json_path("notice", "Select a content type and source first.");
    preview("type=vod&source=popular")
        .await
        .assert_json_path("heading", "Preview dynamic group")
        .assert_json_path(
            "notice",
            "TMDB is not configured. Add your TMDB API key in Settings → TMDB Integration.",
        );

    db::table("settings")
        .filter(col("group").eq("general") & col("name").eq("tmdb_api_key"))
        .delete()
        .await?;
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "tmdb_api_key")
                    .set("payload", db::raw!("'\"a-key\"'::json")),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    for (title, tmdb_id, custom) in [
        ("Zulu", "11", None),
        ("alpha 10", "12", Some("Alpha 10")),
        ("alpha 9", "13", None),
    ] {
        db::table("channels")
            .insert(
                Values::new()
                    .set("name", title)
                    .set("name_custom", custom)
                    .set("tmdb_id", tmdb_id)
                    .set("is_vod", true)
                    .set("user_id", alice.id)
                    .set("playlist_id", news),
            )
            .await?;
    }
    let _http = laravel::http::client::fake().with(
        "*/movie/popular*",
        json!({"results": [
            {"id": 11, "title": "Zulu"},
            {"id": 12, "title": "Alpha 10"},
            {"id": 13, "title": "Alpha 9"},
            {"id": 14, "title": "Missing", "release_date": "2024-05-01"},
            {"id": 11, "title": "Zulu again"},
        ], "total_pages": 1}),
    );
    preview("name=Popular&type=vod&source=popular&pages=1")
        .await
        .assert_json_path("badge.label", "3 entries matched")
        .assert_json_path("badge.tone", "success")
        .assert_json_path("summary", "4 titles returned by TMDB for this rule.")
        .assert_json(json!({
            "heading": "Preview: Popular",
            "notice": null,
            "badge": {"label": "3 entries matched", "tone": "success"},
            "summary": "4 titles returned by TMDB for this rule.",
            "lists": [
                {"title": "In this playlist", "count": null, "items": ["alpha 9", "Alpha 10", "Zulu"], "checked": true, "more": null},
                {"title": "Not in this playlist", "count": 1, "items": ["Missing (2024)"], "checked": false, "more": null},
            ],
        }));
    Ok(())
}

/// A form field by name, at any depth (a repeater's item fields included).
fn form_field<'a>(value: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
    match value {
        serde_json::Value::Object(map)
            if map.get("name").and_then(|found| found.as_str()) == Some(name) && map.contains_key("presence") =>
        {
            Some(value)
        }
        serde_json::Value::Object(map) => map.values().find_map(|child| form_field(child, name)),
        serde_json::Value::Array(items) => items.iter().find_map(|child| form_field(child, name)),
        _ => None,
    }
}

#[laravel::test]
async fn the_form_marks_the_fields_its_inputs_require(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let page = app
        .get("/playlists/create")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia();
    let form = page.prop("form").cloned().unwrap_or_default();
    let field = |name: &str| form_field(&form, name).cloned().unwrap_or_default();

    // Declared `required`, on the source's inputs, and on a repeater's items
    assert_eq!(field("name")["required"], true);
    assert_eq!(field("xtream_username")["required"], true);
    assert_eq!(field("user_agent")["required"], true);
    assert_eq!(field("method")["required"], true);
    // Declared conditions, which the form evaluates
    assert_eq!(
        field("auth_name")["presence"],
        json!([{"rule": "required_if", "parameters": ["auth_option", ["create"]]}])
    );
    assert_eq!(
        field("channel_start")["presence"],
        json!([{"rule": "required_if", "parameters": ["auto_channel_increment", [true]]}])
    );
    assert_eq!(
        field("category")["presence"],
        json!([{"rule": "required_if", "parameters": ["mode", ["select"]]}])
    );
    // Nothing declares it required
    assert_eq!(field("backup_before_sync")["required"], false);
    assert_eq!(field("backup_before_sync")["presence"], json!([]));
    Ok(())
}

#[laravel::test]
async fn the_create_wizard_checks_a_step_before_moving_on(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let step = |only: &str, body: serde_json::Value| {
        app.post("/playlists")
            .acting_as(&alice)
            .header("Precognition", "true")
            .header("Precognition-Validate-Only", only)
            .json(body)
    };

    // The Type step: an M3U source needs a URL or a file, and only the step's fields answer
    step("xtream,url,uploads", json!({"xtream": "0", "url": ""}))
        .await
        .assert_invalid(&["url"])
        .assert_valid(&["name"]);
    step(
        "xtream,url,uploads",
        json!({"xtream": "0", "url": "http://provider.test/list.m3u"}),
    )
    .await
    .assert_successful_precognition();
    // An Xtream account needs its credentials (the form sends the fields it draws, empty or not)
    step(
        "xtream,xtream_url,xtream_username,xtream_password",
        json!({"xtream": "1", "xtream_url": "http://provider.test", "xtream_username": "", "xtream_password": ""}),
    )
    .await
    .assert_invalid(&["xtream_username", "xtream_password"]);
    // The Auth step: a new auth's fields, from `CreateAuth`
    step(
        "auth_option,auth_name,auth_username,auth_password",
        json!({"auth_option": "create", "auth_name": "Viewer"}),
    )
    .await
    .assert_invalid(&["auth_username", "auth_password"]);
    // An existing auth needs one picked
    step(
        "auth_option,existing_auth_id",
        json!({"auth_option": "existing", "existing_auth_id": ""}),
    )
    .await
    .assert_invalid(&["existing_auth_id"]);
    // The Profiles step: an account needs its credentials unless its M3U URL carries them
    let profiles = "additional_profiles,additional_profiles.*,additional_profiles.*.*";
    step(
        profiles,
        json!({"xtream": "1", "additional_profiles": [{"name": "Bare", "url": "http://other.test", "username": "", "password": ""}]}),
    )
    .await
    .assert_invalid(&["additional_profiles.0.username", "additional_profiles.0.password"]);
    step(
        profiles,
        json!({"xtream": "0", "additional_profiles": [{"name": "Pasted", "url": "http://other.test/get.php?username=a&password=b", "username": "", "password": ""}]}),
    )
    .await
    .assert_successful_precognition();

    // Nothing is saved
    assert!(
        !db::table("playlists")
            .filter(col("user_id").eq(alice.id))
            .exists()
            .await?
    );
    Ok(())
}
