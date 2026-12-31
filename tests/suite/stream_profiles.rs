//! Stream Profiles: the list and its tabs, the defaults, the form (with an adaptive profile's
//! rules), Copy to User, and the deletes an adaptive profile's references hold back.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn user(email: &str, is_admin: bool, permissions: Value) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", is_admin)
                .set("permissions", permissions)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn profile(owner: &User, name: &str, backend: &str) -> laravel::Result<i64> {
    db::table("stream_profiles")
        .insert_get_id(
            Values::new()
                .set("user_id", owner.id)
                .set("name", name)
                .set("backend", backend)
                .set("format", "ts")
                .set("args", "-i {input_url}"),
            "id",
        )
        .await
}

#[derive(db::FromRow)]
struct Saved {
    name: String,
    backend: String,
    args: Option<String>,
    format: String,
    cookies_path: Option<String>,
    max_connections: Option<i16>,
    rules: Option<Value>,
    else_stream_profile_id: Option<i64>,
}

async fn saved(id: i64) -> laravel::Result<Saved> {
    db::table("stream_profiles")
        .select([
            "name",
            "backend",
            "args",
            "format",
            "cookies_path",
            "max_connections",
            "rules",
            "else_stream_profile_id",
        ])
        .filter(col("id").eq(id))
        .first()
        .await?
        .or_abort(404)
}

#[laravel::test]
async fn proxy_users_list_their_profiles_by_tab(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", false, json!(["use_proxy"])).await?;
    let bob = user("bob@example.com", false, json!(["use_proxy"])).await?;
    let carol = user("carol@example.com", false, json!([])).await?;
    profile(&alice, "Live", "ffmpeg").await?;
    profile(&alice, "Smart", "adaptive").await?;
    profile(&bob, "Theirs", "ffmpeg").await?;

    app.get("/stream-profiles").acting_as(&carol).await.assert_forbidden();
    app.get("/stream-profiles")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("stream-profiles/Index")
        .equals("table.pagination.total", 2)
        .equals("table.tabs.0.badge", 2)
        .equals("table.tabs.1.badge", 1)
        .equals("table.tabs.2.badge", 1);
    app.get("/stream-profiles?activeTab=adaptive")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.cells.backend", "Adaptive");

    app.post("/stream-profiles/defaults")
        .acting_as(&alice)
        .from("/stream-profiles")
        .await
        .assert_redirect_to("/stream-profiles");
    let count = db::table("stream_profiles")
        .filter(col("user_id").eq(alice.id))
        .count()
        .await?;
    assert_eq!(count, 8);
    Ok(())
}

#[laravel::test]
async fn the_form_saves_a_backend_and_an_adaptive_profile(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", false, json!(["use_proxy"])).await?;
    let target = profile(&alice, "1080p", "ffmpeg").await?;

    app.get("/stream-profiles/create")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("stream-profiles/Edit")
        .equals("form.values.backend", "ffmpeg")
        .equals("form.values.format", "ts");

    // A Streamlink profile keeps its limit
    let response = app
        .post("/stream-profiles")
        .acting_as(&alice)
        .json(json!({
            "name": "Twitch",
            "backend": "streamlink",
            "args": "best",
            "format": "ts",
            "max_connections": 2,
        }))
        .await;
    response.assert_redirect();
    let twitch: i64 = db::table("stream_profiles")
        .filter(col("name").eq("Twitch"))
        .value("id")
        .await?
        .or_abort(404)?;
    let row = saved(twitch).await?;
    assert_eq!(
        (row.backend.as_str(), row.args.as_deref(), row.max_connections),
        ("streamlink", Some("best"), Some(2))
    );

    // An adaptive profile needs its rules, each condition's value, and a fallback
    app.post("/stream-profiles")
        .acting_as(&alice)
        .json(json!({"name": "Smart", "backend": "adaptive", "rules": []}))
        .await
        .assert_invalid(&["rules"]);
    app.post("/stream-profiles")
        .acting_as(&alice)
        .json(json!({
            "name": "Smart",
            "backend": "adaptive",
            "rules": [{"conditions": [{"field": "video.height", "op": ">=", "value": ""}], "stream_profile_id": target.to_string()}],
            "else_stream_profile_id": target.to_string(),
        }))
        .await
        .assert_invalid(&["rules.0.conditions.0.value"]);
    app.post("/stream-profiles")
        .acting_as(&alice)
        .json(json!({
            "name": "Smart",
            "backend": "adaptive",
            "rules": [{
                "conditions": [
                    {"field": "video.height", "op": ">=", "value": "1080"},
                    {"field": "video.codec_name", "op": "in", "values": ["hevc", "h264"]},
                ],
                "stream_profile_id": target.to_string(),
            }],
            "else_stream_profile_id": target.to_string(),
        }))
        .await
        .assert_redirect();
    let smart: i64 = db::table("stream_profiles")
        .filter(col("name").eq("Smart"))
        .value("id")
        .await?
        .or_abort(404)?;
    let row = saved(smart).await?;
    assert_eq!(row.else_stream_profile_id, Some(target));
    assert_eq!(
        row.rules,
        Some(json!([{
            "conditions": [
                {"field": "video.height", "op": ">=", "value": "1080"},
                {"field": "video.codec_name", "op": "in", "value": ["hevc", "h264"]},
            ],
            "stream_profile_id": target,
        }]))
    );

    // The edit page splits a list operator's values back out
    app.get(format!("/stream-profiles/{smart}/edit"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("form.values.rules.0.conditions.1.values", json!(["hevc", "h264"]))
        .equals("form.values.rules.0.conditions.0.value", "1080")
        .equals("form.values.else_stream_profile_id", target.to_string().as_str());

    // Its target can't be deleted while it's used
    app.delete(format!("/stream-profiles/{target}"))
        .acting_as(&alice)
        .from("/stream-profiles")
        .await
        .assert_redirect_to("/stream-profiles");
    assert_eq!(saved(target).await?.name, "1080p");
    app.delete(format!("/stream-profiles/{smart}"))
        .acting_as(&alice)
        .from("/stream-profiles")
        .await
        .assert_redirect_to("/stream-profiles");
    app.delete("/stream-profiles")
        .acting_as(&alice)
        .from("/stream-profiles")
        .json(json!({"keys": [target.to_string()]}))
        .await
        .assert_redirect_to("/stream-profiles");
    let left = db::table("stream_profiles")
        .filter(col("id").eq(target))
        .count()
        .await?;
    assert_eq!(left, 0);

    let edited = saved(twitch).await?;
    assert_eq!(edited.format, "ts");
    Ok(())
}

/// A cookies file is a path on the proxy's host, so only an admin sets one or asks whether it's
/// there. A profile an admin shared keeps its own through a user's edits.
#[laravel::test]
async fn only_admins_set_a_cookies_file(app: Application) -> laravel::Result<()> {
    let http = client::fake().with("*", json!({"valid": true, "message": "Readable"}));
    let admin = user("admin@example.com", true, json!([])).await?;
    let alice = user("alice@example.com", false, json!(["use_proxy"])).await?;
    let form = |name: &str, path: &str| {
        json!({
            "name": name,
            "backend": "streamlink",
            "args": "best",
            "format": "ts",
            "cookies_path": path,
            "max_connections": 2,
        })
    };

    for (who, kept) in [(&admin, Some("/app/cookies.txt")), (&alice, None)] {
        let page = app.get("/stream-profiles/create").acting_as(who).await;
        assert_eq!(page.text().contains("Cookies File Path"), who.is_admin);
        app.post("/stream-profiles")
            .acting_as(who)
            .json(form(&who.name, "/app/cookies.txt"))
            .await
            .assert_redirect();
        let id = db::table("stream_profiles")
            .filter(col("user_id").eq(who.id))
            .value("id")
            .await?
            .or_abort(404)?;
        let row = saved(id).await?;
        assert_eq!((row.cookies_path.as_deref(), row.max_connections), (kept, Some(2)));

        // Shared with its path, which an edit doesn't change
        db::table("stream_profiles")
            .filter(col("id").eq(id))
            .update(Values::new().set("cookies_path", "/app/shared.txt"))
            .await?;
        app.put(format!("/stream-profiles/{id}"))
            .acting_as(who)
            .from("/stream-profiles")
            .json(form("Renamed", "/app/other.txt"))
            .await
            .assert_redirect();
        let row = saved(id).await?;
        let expected = if who.is_admin {
            "/app/other.txt"
        } else {
            "/app/shared.txt"
        };
        assert_eq!(
            (row.name.as_str(), row.cookies_path.as_deref()),
            ("Renamed", Some(expected))
        );
    }

    let verify = || {
        app.post("/stream-profiles/verify-cookies")
            .from("/stream-profiles")
            .json(json!({"cookies_path": "/etc/passwd"}))
    };
    verify().acting_as(&alice).await.assert_forbidden();
    assert!(http.sent().is_empty());
    verify().acting_as(&admin).await.assert_redirect();
    assert_eq!(http.sent().len(), 1);
    Ok(())
}

#[laravel::test]
async fn admins_copy_a_profile_to_users(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true, json!([])).await?;
    let alice = user("alice@example.com", false, json!(["use_proxy"])).await?;
    let mine = profile(&admin, "Shared", "ffmpeg").await?;
    let theirs = profile(&alice, "Private", "ffmpeg").await?;

    app.post(format!("/stream-profiles/{theirs}/copy"))
        .acting_as(&alice)
        .json(json!({"user_ids": [admin.id.to_string()]}))
        .await
        .assert_forbidden();
    app.post(format!("/stream-profiles/{mine}/copy"))
        .acting_as(&admin)
        .from("/stream-profiles")
        .json(json!({"user_ids": [alice.id.to_string()]}))
        .await
        .assert_redirect_to("/stream-profiles");
    let copies = db::table("stream_profiles")
        .filter(col("user_id").eq(alice.id) & col("name").eq("Shared"))
        .count()
        .await?;
    assert_eq!(copies, 1);
    Ok(())
}
