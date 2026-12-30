//! Post Processing: the list, the create and edit form with its checks (metadata merged back,
//! local scripts for admins only), the assignments and logs tabs, the Enabled switch and the
//! deletes.

use app::models::User;
use app::post_process::{Kind, Target};
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn user(email: &str, admin: bool) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", admin)
                .set("permissions", json!(["use_tools"]))
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

#[laravel::test]
async fn a_post_process_is_created_assigned_and_deleted(app: Application) -> laravel::Result<()> {
    let bob = user("bob@example.com", false).await?;
    let eve = user("eve@example.com", false).await?;
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", bob.id),
            "id",
        )
        .await?;

    app.get("/post-processes/create")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("post-processes/Edit")
        .equals("form.values.local", "url")
        .equals("form.values.event", "synced");

    // A local script is for admins only, and a webhook needs a URL
    app.post("/post-processes")
        .acting_as(&bob)
        .json(json!({"name": "Script", "event": "synced", "local": "path", "path": "/bin/sh"}))
        .await
        .assert_invalid(&["local"]);
    app.post("/post-processes")
        .acting_as(&bob)
        .json(json!({"name": "Hook", "event": "synced", "local": "url", "path": "not a url"}))
        .await
        .assert_invalid(&["path"]);
    app.post("/post-processes")
        .acting_as(&bob)
        .json(json!({
            "name": "Hook",
            "event": "synced",
            "local": "url",
            "path": "https://example.com/hook",
            "post": "1",
            "post_vars": [{"variable_name": "bad name", "value": "name"}],
            "conditions": [{"field": "status", "operator": "equals"}],
        }))
        .await
        .assert_invalid(&["post_vars.0.variable_name", "conditions.0.value"]);

    app.post("/post-processes")
        .acting_as(&bob)
        .json(json!({
            "enabled": true,
            "send_failed": true,
            "name": "Hook",
            "event": "synced",
            "local": "url",
            "path": "https://example.com/hook",
            "post": "1",
            "json_body": true,
            "headers": [{"header_name": "Authorization", "header_value": "Token"}],
            "post_vars": [{"variable_name": "playlist_name", "value": "name"}],
            "conditions": [{"field": "status", "operator": "is_true"}],
        }))
        .await
        .assert_redirect();
    let (process, metadata): (i64, Value) = db::table("post_processes")
        .select(["id", "metadata"])
        .filter(col("name").eq("Hook"))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(metadata["post"], json!(true));
    assert_eq!(metadata["send_failed"], json!(true));
    assert_eq!(metadata["post_vars"][0]["variable_name"], json!("playlist_name"));

    // A key the form doesn't edit survives a save
    let mut extra = metadata.clone();
    extra["custom"] = json!("kept");
    db::table("post_processes")
        .filter(col("id").eq(process))
        .update(Values::new().set("metadata", extra))
        .await?;

    app.get("/post-processes")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("post-processes/Index")
        .equals("table.rows.0.cells.name", "Hook")
        .equals("table.rows.0.cells.processes_count", 0)
        .equals("table.rows.0.actions.0", "edit")
        .equals("table.rows.0.actions.1", "delete");
    app.get("/post-processes")
        .acting_as(&eve)
        .await
        .assert_inertia()
        .has_count("table.rows", 0);
    app.get(format!("/post-processes/{process}/edit"))
        .acting_as(&eve)
        .await
        .assert_not_found();

    app.get(format!("/post-processes/{process}/edit"))
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.post", "1")
        .equals("form.values.headers.0.header_name", "Authorization")
        .equals("table.active_tab", "processes");

    app.put(format!("/post-processes/{process}"))
        .acting_as(&bob)
        .json(json!({"name": "Hook 2", "event": "synced", "local": "email", "path": "me@example.com", "subject": "Synced"}))
        .await
        .assert_redirect();
    let metadata: Option<Value> = db::table("post_processes")
        .filter(col("id").eq(process))
        .value("metadata")
        .await?;
    let metadata = metadata.unwrap_or_default();
    assert_eq!(metadata["local"], json!("email"));
    assert_eq!(metadata["subject"], json!("Synced"));
    assert_eq!(metadata["custom"], json!("kept"));

    // Assigning: only the user's own playlists
    app.post(format!("/post-processes/{process}/processes"))
        .acting_as(&bob)
        .json(json!({"processable_type": "playlist"}))
        .await
        .assert_invalid(&["playlist_id"]);
    app.post(format!("/post-processes/{process}/processes"))
        .acting_as(&bob)
        .json(json!({"processable_type": "playlist", "playlist_id": playlist.to_string()}))
        .await
        .assert_redirect();
    app.get(format!("/post-processes/{process}/edit"))
        .acting_as(&bob)
        .await
        .assert_inertia()
        .equals("table.rows.0.cells.name", "Provider")
        .equals("table.rows.0.descriptions.name", "Playlist");
    let assignment: Option<i64> = db::table("processables")
        .filter(col("post_process_id").eq(process))
        .value("id")
        .await?;
    app.delete(format!(
        "/post-processes/{process}/processes/{}",
        assignment.unwrap_or_default()
    ))
    .acting_as(&bob)
    .await
    .assert_redirect();
    assert_eq!(
        db::table("processables")
            .filter(col("post_process_id").eq(process))
            .count()
            .await?,
        0
    );

    // Logs
    let log: i64 = db::table("post_process_logs")
        .insert_get_id(
            Values::new()
                .set("post_process_id", process)
                .set("name", "Provider")
                .set("type", "synced")
                .set("status", "success")
                .set("message", "Done")
                .set("created_at", laravel::now()),
            "id",
        )
        .await?;
    app.get(format!("/post-processes/{process}/edit?activeTab=logs"))
        .acting_as(&bob)
        .await
        .assert_inertia()
        .equals("table.active_tab", "logs")
        .equals("table.rows.0.cells.status", "success");
    app.delete(format!("/post-processes/{process}/logs/{log}"))
        .acting_as(&bob)
        .await
        .assert_redirect();
    assert_eq!(
        db::table("post_process_logs")
            .filter(col("post_process_id").eq(process))
            .count()
            .await?,
        0
    );

    app.put(format!("/post-processes/{process}/flags"))
        .acting_as(&bob)
        .json(json!({"enabled": false}))
        .await
        .assert_redirect();
    app.delete(format!("/post-processes/{process}"))
        .acting_as(&eve)
        .await
        .assert_not_found();
    app.delete(format!("/post-processes/{process}"))
        .acting_as(&bob)
        .await
        .assert_redirect_to("/post-processes");
    assert_eq!(db::table("post_processes").count().await?, 0);
    Ok(())
}

/// A post process of the user's.
async fn post_process(owner: &User, metadata: Value, conditions: Value) -> laravel::Result<i64> {
    db::table("post_processes")
        .insert_get_id(
            Values::new()
                .set("name", "Hook")
                .set("enabled", true)
                .set("event", "synced")
                .set("user_id", owner.id)
                .set("metadata", metadata)
                .set("conditions", conditions),
            "id",
        )
        .await
}

async fn provider(owner: &User) -> laravel::Result<Target> {
    let id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("status", "completed")
                .set("sync_time", 12.5)
                .set("user_id", owner.id),
            "id",
        )
        .await?;
    Ok(Target {
        kind: Kind::Playlist,
        id,
        attributes: None,
    })
}

/// The process's logs, the oldest first.
async fn logs(process: i64) -> laravel::Result<Vec<(String, String)>> {
    db::table("post_process_logs")
        .select(["status", "message"])
        .filter(col("post_process_id").eq(process))
        .order_by(col("id").asc())
        .get()
        .await
}

#[laravel::test]
async fn a_webhook_is_sent_what_the_sync_changed(_app: Application) -> laravel::Result<()> {
    let http = client::fake().with("http://8.8.8.8/*", "Thanks");
    let bob = user("bob@example.com", false).await?;
    let playlist = provider(&bob).await?;
    let status: i64 = db::table("playlist_sync_statuses")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("user_id", bob.id)
                .set("playlist_id", playlist.id)
                .set("sync_stats", json!({"time": 7.25})),
            "id",
        )
        .await?;
    for (kind, change, name) in [
        ("group", "added", "News"),
        ("channel", "added", "One"),
        ("channel", "added", "Two"),
        ("channel", "removed", "Three"),
    ] {
        db::table("playlist_sync_status_logs")
            .insert(
                Values::new()
                    .set("name", name)
                    .set("type", kind)
                    .set("status", change)
                    .set("meta", json!({}))
                    .set("user_id", bob.id)
                    .set("playlist_id", playlist.id)
                    .set("playlist_sync_status_id", status),
            )
            .await?;
    }
    let variables = json!([
        {"variable_name": "playlist", "value": "name"},
        {"variable_name": "took", "value": "time"},
        {"variable_name": "added", "value": "added_channels"},
        {"variable_name": "names", "value": "added_channel_names"},
    ]);

    // Sent as JSON, as a form, and in a GET's query
    let json_hook = post_process(
        &bob,
        json!({
            "local": "url", "path": "http://8.8.8.8/json", "post": true, "json_body": true,
            "headers": [{"header_name": "Authorization", "header_value": "Token"}],
            "post_vars": variables,
        }),
        json!([{"field": "added_channels", "operator": "greater_than", "value": "1"}]),
    )
    .await?;
    let form_hook = post_process(
        &bob,
        json!({"local": "url", "path": "http://8.8.8.8/form", "post": true, "post_vars": variables}),
        json!([]),
    )
    .await?;
    let get_hook = post_process(
        &bob,
        json!({"local": "url", "path": "http://8.8.8.8/get?key=1", "post_vars": variables}),
        json!([]),
    )
    .await?;
    for hook in [json_hook, form_hook, get_hook] {
        app::post_process::run(hook, &playlist, Some(status)).await?;
        assert_eq!(logs(hook).await?, [("success".into(), "Thanks".into())]);
    }
    let sent = http.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0].header("Authorization"), Some("Token"));
    assert_eq!(
        sent[0].json::<Value>()?,
        json!({"playlist": "Provider", "took": 7.25, "added": 2, "names": "One • Two"})
    );
    let encoded = "playlist=Provider&took=7.25&added=2&names=One";
    assert!(String::from_utf8_lossy(sent[1].body()).starts_with(encoded));
    assert_eq!((sent[2].method().as_str(), sent[2].body()), ("GET", &b""[..]));
    assert!(
        sent[2]
            .url()
            .starts_with(&format!("http://8.8.8.8/get?key=1&{encoded}"))
    );

    // Not met, nothing is sent
    let skipped = post_process(
        &bob,
        json!({"local": "url", "path": "http://8.8.8.8/json"}),
        json!([{"field": "removed_channels", "operator": "greater_than", "value": "1"}]),
    )
    .await?;
    app::post_process::run(skipped, &playlist, Some(status)).await?;
    assert_eq!(logs(skipped).await?[0].0, "skipped");
    http.assert_sent_count(3);

    // Its owner hears of each run
    let told = db::table("notifications")
        .filter(col("notifiable_id").eq(bob.id))
        .count()
        .await?;
    assert_eq!(told, 3);
    Ok(())
}

/// A webhook may answer with a redirect. Its credentials follow on its own host, and go to no
/// other.
#[laravel::test]
async fn a_webhooks_credentials_stay_on_its_own_host(_app: Application) -> laravel::Result<()> {
    let moved = |status: u16, to: &str| client::response().status(status).header("Location", to);
    let http = client::fake()
        .with("http://8.8.8.8/hook", moved(307, "/moved"))
        .with("http://8.8.8.8/moved", moved(302, "http://8.8.4.4/other"))
        .with("http://8.8.4.4/other", "Thanks")
        .with("http://8.8.8.8/inside", moved(302, "http://127.0.0.1/admin"))
        .prevent_stray_requests();
    let bob = user("bob@example.com", false).await?;
    let playlist = provider(&bob).await?;
    let hook = |path: &str| {
        json!({
            "local": "url", "path": path, "post": true, "json_body": true,
            "headers": [
                {"header_name": "authorization", "header_value": "Bearer token"},
                {"header_name": "Cookie", "header_value": "session=1"},
                {"header_name": "X-Kept", "header_value": "yes"},
            ],
            "post_vars": [{"variable_name": "playlist", "value": "name"}],
        })
    };
    let process = post_process(&bob, hook("http://8.8.8.8/hook"), json!([])).await?;
    app::post_process::run(process, &playlist, None).await?;

    assert_eq!(logs(process).await?, [("success".into(), "Thanks".into())]);
    let sent = http.sent();
    let hop = |index: usize| {
        let request = &sent[index];
        (
            request.url().to_owned(),
            request.method().to_string(),
            request.header("Authorization").map(str::to_owned),
            request.header("Cookie").map(str::to_owned),
            request.header("X-Kept").map(str::to_owned),
        )
    };
    let credentials = || (Some("Bearer token".to_owned()), Some("session=1".to_owned()));
    let (token, cookie) = credentials();
    let kept = Some("yes".to_owned());
    // A 307 sends the same request again, a 302 a plain GET
    assert_eq!(
        hop(1),
        (
            "http://8.8.8.8/moved".into(),
            "POST".into(),
            token,
            cookie,
            kept.clone()
        )
    );
    assert_eq!(hop(2), ("http://8.8.4.4/other".into(), "GET".into(), None, None, kept));

    // Nor is one followed to a private address
    let process = post_process(&bob, hook("http://8.8.8.8/inside"), json!([])).await?;
    app::post_process::run(process, &playlist, None).await?;
    let (status, message) = logs(process).await?.pop().unwrap_or_default();
    assert_eq!(status, "error");
    assert!(message.contains("private/reserved"), "{message}");
    http.assert_not_sent(|request| request.url().contains("127.0.0.1"));
    Ok(())
}

#[laravel::test]
async fn a_script_runs_only_for_an_admin(_app: Application) -> laravel::Result<()> {
    let folder = std::env::temp_dir().join(format!("m3ue-post-process-{}", laravel::str::uuid()));
    std::fs::create_dir_all(&folder)?;
    let script = |name: &str, body: &str| -> laravel::Result<String> {
        use std::os::unix::fs::PermissionsExt;
        let path = folder.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n"))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        Ok(path.to_string_lossy().into_owned())
    };
    let greets = script("greets.sh", "echo \"$PLAYLIST synced\"")?;
    let fails = script("fails.sh", "echo \"No disk\" >&2; exit 3")?;
    let metadata = |path: &str| {
        json!({
            "local": "path", "path": path,
            "script_vars": [{"export_name": "PLAYLIST", "value": "name"}],
        })
    };
    let admin = user("admin@example.com", true).await?;
    let bob = user("bob@example.com", false).await?;
    for (owner, path, status, says) in [
        (&admin, greets.as_str(), "success", "Provider synced"),
        (&admin, fails.as_str(), "error", "No disk"),
        (&admin, "/nowhere/at/all.sh", "error", "was not found"),
        (&bob, greets.as_str(), "error", "owned by an admin"),
    ] {
        let process = post_process(owner, metadata(path), json!([])).await?;
        app::post_process::run(process, &provider(owner).await?, None).await?;
        let (logged, message) = logs(process).await?.pop().unwrap_or_default();
        assert_eq!(logged, status, "{message}");
        assert!(message.contains(says), "{message}");
    }
    std::fs::remove_dir_all(&folder)?;
    Ok(())
}

/// A failed sync is only told to the post processes that ask for it, and each keeps its newest
/// 50 logs.
#[laravel::test]
async fn failures_are_sent_on_request_and_old_logs_dropped(_app: Application) -> laravel::Result<()> {
    let http = client::fake().with("*", client::response().status(500));
    let bob = user("bob@example.com", false).await?;
    let playlist = provider(&bob).await?;
    db::table("playlists")
        .filter(col("id").eq(playlist.id))
        .update(Values::new().set("status", "failed"))
        .await?;
    let quiet = post_process(&bob, json!({"path": "http://8.8.8.8/"}), json!([])).await?;
    app::post_process::run(quiet, &playlist, None).await?;
    http.assert_nothing_sent();
    assert!(logs(quiet).await?.is_empty());

    let told = post_process(&bob, json!({"path": "http://8.8.8.8/", "send_failed": true}), json!([])).await?;
    for at in 0..50 {
        db::table("post_process_logs")
            .insert(
                Values::new()
                    .set("post_process_id", told)
                    .set("name", "Provider")
                    .set("type", "synced")
                    .set("status", "success")
                    .set("message", format!("Run {at}"))
                    .set("created_at", format!("2026-01-01 00:00:{at:02}")),
            )
            .await?;
    }
    app::post_process::run(told, &playlist, None).await?;
    let kept = logs(told).await?;
    assert_eq!(kept.len(), 50);
    assert_eq!(kept[0].1, "Run 1");
    assert_eq!(kept[49], ("error".into(), "Request failed (HTTP 500)".into()));

    // One that's gone, or whose playlist is, does nothing
    app::post_process::run(told + 1000, &playlist, None).await?;
    let gone = Target {
        id: playlist.id + 1000,
        ..playlist
    };
    app::post_process::run(told, &gone, None).await?;
    http.assert_sent_count(1);
    Ok(())
}
