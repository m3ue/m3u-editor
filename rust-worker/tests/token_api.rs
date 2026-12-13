//! The token API's own answers: authentication, the methods a route doesn't take, its
//! validation errors (in JSON or form bodies) and the `Group` model's deleted hook.

use app::models::{OutputUser, User};
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel_sanctum::HasApiTokens;
use serde_json::{Value, json};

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

/// A personal access token of the user's, as the `Authorization` header.
async fn bearer(user: &User) -> laravel::Result<String> {
    let owner = OutputUser::query().find(user.id).await?.or_abort(404)?;
    let token = owner
        .create_token("api".to_owned())
        .abilities(vec!["*".to_owned()])
        .await?;
    Ok(format!("Bearer {}", token.plain_text_token))
}

async fn playlist(user: &User, config: Value) -> laravel::Result<i64> {
    db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "News")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user.id)
                .set("url", "https://example.com/list.m3u")
                .set("sync_interval", "0 0 * * *")
                .set("auto_sync_to_custom_config", config),
            "id",
        )
        .await
}

async fn group(user: &User, playlist_id: i64) -> laravel::Result<i64> {
    db::table("groups")
        .insert_get_id(
            Values::new()
                .set("name", "Sports")
                .set("name_internal", "Sports")
                .set("user_id", user.id)
                .set("playlist_id", playlist_id)
                .set("custom", true),
            "id",
        )
        .await
}

async fn channel(user: &User, playlist_id: i64) -> laravel::Result<i64> {
    db::table("channels")
        .insert_get_id(
            Values::new()
                .set("title", "One")
                .set("name", "One")
                .set("url", "https://example.com/one.ts")
                .set("user_id", user.id)
                .set("playlist_id", playlist_id),
            "id",
        )
        .await
}

#[laravel::test]
async fn answers_without_a_token_and_for_other_methods_in_json(app: Application) -> laravel::Result<()> {
    app.get("/user/playlists")
        .await
        .assert_status(401)
        .assert_json(json!({ "message": "Unauthenticated." }));
    app.get("/user/playlists")
        .header("Authorization", "Bearer 1|not-a-token")
        .await
        .assert_status(401);

    app.get("/group")
        .await
        .assert_status(405)
        .assert_header("allow", "POST")
        .assert_json(json!({
            "message": "The GET method is not supported for route group. Supported methods: POST.",
        }));

    let alice = user("alice@example.com").await?;
    app.get("/channel/abc")
        .header("Authorization", bearer(&alice).await?)
        .await
        .assert_status(405)
        .assert_json(json!({
            "message": "The GET method is not supported for route channel/abc. Supported methods: PATCH.",
        }));
    // A missing route is Laravel's page, or JSON when the request asks for it
    app.get("/group/abc").await.assert_not_found();
    app.get("/group/abc")
        .header("Accept", "application/json")
        .await
        .assert_not_found()
        .assert_json(json!({ "message": "The route group/abc could not be found." }));
    Ok(())
}

#[laravel::test]
async fn refuses_invalid_channel_writes_as_laravel_does(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let token = bearer(&alice).await?;
    let playlist_id = playlist(&alice, Value::Null).await?;
    let one = channel(&alice, playlist_id).await?;

    app.patch(format!("/channel/{one}"))
        .header("Authorization", token.clone())
        .json(json!({ "enabled": "maybe", "channel_minor": 0, "url": "not a url" }))
        .await
        .assert_status(422)
        .assert_json(json!({
            "message": "The url field must be a valid URL. (and 2 more errors)",
            "errors": {
                "url": ["The url field must be a valid URL."],
                "enabled": ["The enabled field must be true or false."],
                "channel_minor": ["The channel minor field must be at least 1."],
            },
        }));

    app.post("/channel/toggle")
        .header("Authorization", token.clone())
        .json(json!({ "ids": [one, 999_999], "enabled": true }))
        .await
        .assert_status(422)
        .assert_json(json!({ "errors": { "ids.1": ["The selected ids.1 is invalid."] } }));

    // A form body, its text kept as sent and its numbers and booleans read from text
    app.patch(format!("/channel/{one}"))
        .header("Authorization", token)
        .form([("title", " Padded "), ("enabled", "0"), ("channel_number", "7")])
        .await
        .assert_ok();
    let (title, enabled, number): (Option<String>, bool, Option<i32>) = db::table("channels")
        .select(["title_custom", "enabled", "channel"])
        .filter(col("id").eq(one))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(title.as_deref(), Some(" Padded "));
    assert!(!enabled);
    assert_eq!(number, Some(7));
    Ok(())
}

#[laravel::test]
async fn a_deleted_group_leaves_its_playlists_auto_sync_rules(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let token = bearer(&alice).await?;
    let playlist_id = playlist(&alice, json!([{ "type": "live_groups", "groups": [] }])).await?;
    let sports = group(&alice, playlist_id).await?;
    db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .update(Values::new().set(
            "auto_sync_to_custom_config",
            json!([{ "type": "live_groups", "groups": [sports, 4242] }]),
        ))
        .await?;

    app.delete(format!("/group/{sports}"))
        .header("Authorization", token.clone())
        .json(json!({ "target_group_id": "nope" }))
        .await
        .assert_status(422)
        .assert_json(json!({ "errors": { "target_group_id": ["The target group id field must be an integer."] } }));

    app.delete(format!("/group/{sports}"))
        .header("Authorization", token)
        .await
        .assert_ok()
        .assert_json(json!({ "success": true, "data": { "id": sports } }));
    let config: Option<Value> = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .value("auto_sync_to_custom_config")
        .await?;
    assert_eq!(config, Some(json!([{ "type": "live_groups", "groups": [4242] }])));
    Ok(())
}
