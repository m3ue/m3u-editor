//! API Tokens: the user's own Sanctum tokens, created (shown once), edited and deleted.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel_sanctum::PersonalAccessToken;
use serde_json::json;

async fn user(email: &str, permissions: serde_json::Value) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", false)
                .set("permissions", permissions)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn token(owner: &User, name: &str) -> laravel::Result<i64> {
    db::table("personal_access_tokens")
        .insert_get_id(
            Values::new()
                .set("tokenable_type", "App\\Models\\User")
                .set("tokenable_id", owner.id)
                .set("name", name)
                .set("token", format!("hash-{name}"))
                .set("abilities", r#"["view"]"#)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await
}

async fn find(id: i64) -> laravel::Result<Option<PersonalAccessToken>> {
    PersonalAccessToken::query()
        .filter(PersonalAccessToken::id.eq(id))
        .first()
        .await
}

/// A date the picker allows, `days` from today.
fn in_days(days: i64) -> String {
    (laravel::now().date() + days.days()).to_string()
}

#[laravel::test]
async fn users_with_tools_list_their_own_tokens(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", json!(["use_tools"])).await?;
    let bob = user("bob@example.com", json!(["use_tools"])).await?;
    let carol = user("carol@example.com", json!([])).await?;
    let mine = token(&alice, "mine").await?;
    token(&bob, "theirs").await?;

    app.get("/personal-access-tokens")
        .acting_as(&carol)
        .await
        .assert_forbidden();
    app.get("/personal-access-tokens")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("api-tokens/Index")
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.key", mine.to_string().as_str())
        .equals("table.rows.0.cells.abilities", json!(["view"]))
        .equals("table.rows.0.values.abilities", json!(["view"]))
        .equals(
            "table.header_actions.0.fields.1.input.default",
            json!(["create", "view", "update"]),
        );
    Ok(())
}

#[laravel::test]
async fn creating_a_token_shows_it_once(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", json!(["use_tools"])).await?;
    let create = |body: serde_json::Value| {
        app.post("/personal-access-tokens")
            .acting_as(&alice)
            .from("/personal-access-tokens")
            .json(body)
    };

    create(json!({"name": "", "abilities": ["root"]}))
        .await
        .assert_invalid(&["name", "abilities.0"]);
    // The picker's range: tomorrow at the earliest, ten years out at the latest
    create(json!({"name": "cli", "abilities": ["view"], "expires_at": in_days(0)}))
        .await
        .assert_invalid(&["expires_at"]);
    create(json!({"name": "cli", "abilities": ["view"], "expires_at": in_days(3700)}))
        .await
        .assert_invalid(&["expires_at"]);

    let expires = in_days(5);
    let response = create(json!({"name": "cli", "abilities": ["create", "view"], "expires_at": expires})).await;
    response.assert_redirect_to("/personal-access-tokens");
    let page = app
        .get("/personal-access-tokens")
        .acting_as(&alice)
        .with_cookies_from(&response)
        .await
        .assert_inertia();
    page.flash("toast.message", "API Token Created");
    let description = page.page().flash["toast"]["description"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let plain_text = description.rsplit(": ").next().unwrap_or_default();
    let created = PersonalAccessToken::find_token(plain_text).await?.or_abort(404)?;
    assert_eq!(created.tokenable_id, alice.id);
    assert_eq!(created.name, "cli");
    assert_eq!(created.ability_list(), ["create", "view"]);
    let expires_at = created.expires_at.map(|at| at.to_string());
    assert_eq!(expires_at, Some(format!("{expires}T00:00:00Z")));

    // No expiry is allowed
    create(json!({"name": "forever", "abilities": ["view"]}))
        .await
        .assert_redirect_to("/personal-access-tokens");
    let forever = PersonalAccessToken::query()
        .filter(PersonalAccessToken::name.eq("forever"))
        .first()
        .await?
        .or_abort(404)?;
    assert!(forever.expires_at.is_none());
    Ok(())
}

#[laravel::test]
async fn users_edit_and_delete_only_their_own_tokens(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", json!(["use_tools"])).await?;
    let bob = user("bob@example.com", json!(["use_tools"])).await?;
    let mine = token(&alice, "mine").await?;
    let other = token(&alice, "other").await?;
    let theirs = token(&bob, "theirs").await?;

    app.put(format!("/personal-access-tokens/{mine}"))
        .acting_as(&alice)
        .from("/personal-access-tokens")
        .json(json!({"name": "renamed", "abilities": ["update", "delete"], "expires_at": in_days(2)}))
        .await
        .assert_redirect_to("/personal-access-tokens");
    let edited = find(mine).await?.or_abort(404)?;
    assert_eq!(edited.name, "renamed");
    assert_eq!(edited.ability_list(), ["update", "delete"]);
    assert!(edited.expires_at.is_some());

    app.put(format!("/personal-access-tokens/{theirs}"))
        .acting_as(&alice)
        .json(json!({"name": "x", "abilities": ["view"]}))
        .await
        .assert_not_found();
    app.delete(format!("/personal-access-tokens/{theirs}"))
        .acting_as(&alice)
        .await
        .assert_not_found();

    app.delete(format!("/personal-access-tokens/{mine}"))
        .acting_as(&alice)
        .from("/personal-access-tokens")
        .await
        .assert_redirect_to("/personal-access-tokens");
    assert!(find(mine).await?.is_none());

    // The bulk delete skips tokens that aren't the user's
    app.delete("/personal-access-tokens")
        .acting_as(&alice)
        .from("/personal-access-tokens")
        .json(json!({"keys": [other.to_string(), theirs.to_string()]}))
        .await
        .assert_redirect_to("/personal-access-tokens");
    assert!(find(other).await?.is_none());
    assert!(find(theirs).await?.is_some());
    Ok(())
}
