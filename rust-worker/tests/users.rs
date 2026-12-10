//! Users: the list of non-admin accounts, and creating, editing, notifying, impersonating and
//! deleting them.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::hash;
use laravel::testing::prelude::*;
use serde_json::json;

async fn user(name: &str, email: &str, is_admin: bool) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", is_admin)
                .set("permissions", json!(["use_proxy", "use_tools"]))
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    find(id).await
}

async fn find(id: i64) -> laravel::Result<User> {
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn titles(user_id: i64) -> laravel::Result<Vec<(String, String)>> {
    db::table("notifications")
        .select([
            db::raw!("data::json->>'title'").alias("title"),
            db::raw!("data::json->>'status'").alias("status"),
        ])
        .filter(col("notifiable_id").eq(user_id))
        .get()
        .await
}

#[laravel::test]
async fn admins_list_the_other_accounts(app: Application) -> laravel::Result<()> {
    let admin = user("admin", "admin@example.com", true).await?;
    let alice = user("alice", "alice@example.com", false).await?;
    user("bob", "bob@example.com", false).await?;

    app.get("/users").acting_as(&alice).await.assert_forbidden();
    app.get("/users")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("users/Index")
        .equals("table.pagination.total", 2)
        .equals("table.rows.0.key", alice.id.to_string().as_str())
        .equals("table.rows.0.cells.permissions", json!(["Use Proxy", "Use Tools"]))
        .equals("table.rows.0.values.permissions", json!(["use_proxy", "use_tools"]))
        .equals("table.rows.0.values.must_change_password", false)
        .equals("table.header_actions.1.fields.2.input.bulk_toggleable", true)
        .equals("table.record_action", serde_json::Value::Null);
    app.get("/users?search=BOB@")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.cells.name", "bob");
    Ok(())
}

#[laravel::test]
async fn admins_create_and_edit_users(app: Application) -> laravel::Result<()> {
    let admin = user("admin", "admin@example.com", true).await?;
    let alice = user("alice", "alice@example.com", false).await?;

    // The email is unique, and the password required
    app.post("/users")
        .acting_as(&admin)
        .from("/users")
        .json(json!({"name": "carol", "email": "alice@example.com", "permissions": ["use_proxy"]}))
        .await
        .assert_invalid(&["email", "password"]);
    app.post("/users")
        .acting_as(&admin)
        .from("/users")
        .json(json!({"name": "carol", "email": "carol@example.com", "permissions": ["use_root"], "password": "secret-123"}))
        .await
        .assert_invalid(&["permissions.0"]);
    app.post("/users")
        .acting_as(&admin)
        .from("/users")
        .json(json!({
            "name": "carol",
            "email": "carol@example.com",
            "permissions": ["use_proxy", "use_scrubber"],
            "must_change_password": true,
            "password": "secret-123",
        }))
        .await
        .assert_redirect_to("/users");
    let carol = User::query()
        .filter(col("email").eq("carol@example.com"))
        .first()
        .await?
        .or_abort(404)?;
    assert!(!carol.is_admin && carol.must_change_password);
    assert_eq!(carol.permission_names(), ["use_proxy", "use_scrubber"]);
    assert!(hash::check("secret-123", &carol.password).await);
    let stamped: Option<String> = db::table("users")
        .select([db::raw!("created_at::text").alias("created_at")])
        .filter(col("id").eq(carol.id))
        .value("created_at")
        .await?;
    assert!(stamped.is_some());

    // Saving keeps the password unless "Update Password" is on, and an email can stay its own
    let edit = |body: serde_json::Value| {
        app.put(format!("/users/{}", alice.id))
            .acting_as(&admin)
            .from("/users")
            .json(body)
    };
    edit(json!({"name": "alicia", "email": "alice@example.com", "permissions": [], "update_password": false}))
        .await
        .assert_redirect_to("/users");
    let edited = find(alice.id).await?;
    assert_eq!((edited.name.as_str(), edited.permission_names().len()), ("alicia", 0));
    assert_eq!(edited.password, alice.password);
    edit(json!({"name": "alicia", "email": "carol@example.com", "update_password": true}))
        .await
        .assert_invalid(&["email", "password"]);
    edit(json!({"name": "alicia", "email": "alice@example.com", "update_password": true, "password": "new-pass-1"}))
        .await
        .assert_redirect_to("/users");
    assert!(hash::check("new-pass-1", &find(alice.id).await?.password).await);

    // Admins aren't listed, so they can't be edited here
    app.put(format!("/users/{}", admin.id))
        .acting_as(&admin)
        .json(json!({"name": "x", "email": "admin@example.com"}))
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn admins_notify_users(app: Application) -> laravel::Result<()> {
    let admin = user("admin", "admin@example.com", true).await?;
    let alice = user("alice", "alice@example.com", false).await?;
    let bob = user("bob", "bob@example.com", false).await?;
    let note = |extra: serde_json::Value| {
        let mut body = json!({"subject": "Heads up", "message": "Maintenance tonight", "type": "warning"});
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        body
    };

    app.post(format!("/users/{}/notify", alice.id))
        .acting_as(&admin)
        .from("/users")
        .json(note(json!({"notify_self": true})))
        .await
        .assert_redirect_to("/users");
    assert_eq!(titles(alice.id).await?, [("Heads up".to_owned(), "warning".to_owned())]);
    assert_eq!(titles(admin.id).await?.len(), 1);

    app.post("/users/notify")
        .acting_as(&admin)
        .from("/users")
        .json(note(json!({"keys": [bob.id.to_string(), admin.id.to_string()]})))
        .await
        .assert_redirect_to("/users");
    assert_eq!(titles(bob.id).await?.len(), 1);
    // The admin isn't a listed user, so only "Notify Myself" reaches them
    assert_eq!(titles(admin.id).await?.len(), 1);

    app.post("/users/notify-all")
        .acting_as(&admin)
        .from("/users")
        .json(note(json!({})))
        .await
        .assert_redirect_to("/users");
    assert_eq!((titles(alice.id).await?.len(), titles(bob.id).await?.len()), (2, 2));
    assert_eq!(titles(admin.id).await?.len(), 1);

    app.post("/users/notify-all")
        .acting_as(&alice)
        .json(note(json!({})))
        .await
        .assert_forbidden();
    Ok(())
}

#[laravel::test]
async fn admins_impersonate_users_and_come_back(app: Application) -> laravel::Result<()> {
    let admin = user("admin", "admin@example.com", true).await?;
    let alice = user("alice", "alice@example.com", false).await?;
    let other_admin = user("root", "root@example.com", true).await?;

    app.post(format!("/users/{}/impersonate", alice.id))
        .acting_as(&admin)
        .await
        .assert_redirect_to("/")
        .assert_session_has("impersonated_by", admin.id)
        .assert_authenticated_as(&alice);
    app.post(format!("/users/{}/impersonate", other_admin.id))
        .acting_as(&admin)
        .await
        .assert_not_found();
    app.post(format!("/users/{}/impersonate", admin.id))
        .acting_as(&alice)
        .await
        .assert_forbidden();

    // The page shows who, and leaving signs the admin back in
    app.get("/")
        .acting_as(&alice)
        .with_session(json!({"impersonated_by": admin.id}))
        .await
        .assert_inertia()
        .equals("impersonating", true)
        .equals("user.name", "alice");
    app.post("/impersonate/leave")
        .acting_as(&alice)
        .with_session(json!({"impersonated_by": admin.id}))
        .await
        .assert_redirect_to("/users")
        .assert_session_missing("impersonated_by")
        .assert_authenticated_as(&admin);
    app.post("/impersonate/leave")
        .acting_as(&alice)
        .await
        .assert_forbidden();
    Ok(())
}

#[laravel::test]
async fn admins_delete_users(app: Application) -> laravel::Result<()> {
    let admin = user("admin", "admin@example.com", true).await?;
    let alice = user("alice", "alice@example.com", false).await?;
    let bob = user("bob", "bob@example.com", false).await?;
    let carol = user("carol", "carol@example.com", false).await?;

    app.delete(format!("/users/{}", alice.id))
        .acting_as(&bob)
        .await
        .assert_forbidden();
    app.delete(format!("/users/{}", alice.id))
        .acting_as(&admin)
        .from("/users")
        .await
        .assert_redirect_to("/users");
    app.delete("/users")
        .acting_as(&admin)
        .from("/users")
        .json(json!({"keys": [bob.id.to_string(), admin.id.to_string()]}))
        .await
        .assert_redirect_to("/users");
    let left: Vec<i64> = db::table("users").order_by(col("id").asc()).pluck("id").await?;
    assert_eq!(left, [admin.id, carol.id]);
    Ok(())
}
