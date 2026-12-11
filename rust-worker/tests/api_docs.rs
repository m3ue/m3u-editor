//! The API documentation (Scramble's): the editor's API routes, for admins once Settings turns
//! the docs on.

use app::models::User;
use laravel::db::{self, Json, Values, col};
use laravel::testing::prelude::*;

async fn user(email: &str, is_admin: bool) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", is_admin),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn show_api_docs(on: bool) -> laravel::Result<()> {
    db::table("settings")
        .filter(col("group").eq("general") & col("name").eq("show_api_docs"))
        .delete()
        .await?;
    db::table("settings")
        .insert(
            Values::new()
                .set("group", "general")
                .set("name", "show_api_docs")
                .set("payload", Json(serde_json::json!(on))),
        )
        .await?;
    Ok(())
}

#[laravel::test]
async fn the_docs_are_for_admins_once_settings_turns_them_on(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    let member = user("member@example.com", false).await?;

    show_api_docs(false).await?;
    app.get("/docs/api.json").acting_as(&admin).await.assert_forbidden();

    show_api_docs(true).await?;
    app.get("/docs/api.json").acting_as(&member).await.assert_forbidden();
    app.get("/docs/api").acting_as(&admin).await.assert_ok();
    let document = app.get("/docs/api.json").acting_as(&admin).await;
    document.assert_ok();
    let document = document.json();

    assert_eq!(document["info"]["title"], "m3u editor API");
    assert!(document["components"]["securitySchemes"]["http"].is_object());
    let paths = document["paths"].as_object().expect("the paths");
    assert_eq!(paths["/channel/get"]["get"]["tags"][0], "Channel");
    assert_eq!(paths["/channel/get"]["get"]["operationId"], "get-channel-get");
    assert!(paths.contains_key("/player_api.php"));
    assert!(paths.contains_key("/user/playlists"));
    // Not the UI's own routes, the short URLs, or the 405 answers
    assert!(!paths.contains_key("/user/password"));
    assert!(!paths.keys().any(|path| path.starts_with("/playlist/v/")));
    assert!(paths["/channel/toggle"].get("get").is_none());
    Ok(())
}
