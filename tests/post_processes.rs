//! Post Processing: the list, the create and edit form with its checks (metadata merged back,
//! local scripts for admins only), the assignments and logs tabs, the Enabled switch and the
//! deletes.

use app::models::User;
use laravel::db::{self, Values, col};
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
