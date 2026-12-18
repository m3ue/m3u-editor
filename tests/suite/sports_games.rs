//! Sports (`SportsGames`): the page while Sports is on, the league picker and the picks kept
//! between visits, and a day's games.

use app::models::User;
use laravel::db::{self, Json, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::json;

async fn setting(name: &str, value: serde_json::Value) -> laravel::Result<()> {
    db::table("settings")
        .filter(col("group").eq("general") & col("name").eq(name))
        .delete()
        .await?;
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", name)
                    .set("payload", Json(value)),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    Ok(())
}

async fn user(email: &str) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", false)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

#[laravel::test]
async fn games_are_shown_for_the_picked_leagues(app: Application) -> laravel::Result<()> {
    let _http = client::fake().with("*", json!({"events": [], "leagues": [], "sports": []}));
    let bob = user("bob@example.com").await?;
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", bob.id),
            "id",
        )
        .await?;

    setting("sports_espn_enabled", json!(false)).await?;
    setting("sports_tsdb_enabled", json!(false)).await?;
    app.get("/sports-games").acting_as(&bob).await.assert_forbidden();

    setting("sports_espn_enabled", json!(true)).await?;
    let response = app.get("/sports-games?day=1999-01-01").acting_as(&bob).await;
    let page = response.assert_ok().assert_inertia();
    page.component("sports-games/Index")
        .equals("playlist_id", playlist)
        .equals("playlists.0.label", "Provider")
        .equals("max_leagues", 30);
    // Out of reach, so today
    let props = &page.page().props;
    assert_eq!(props["day"], props["today"]);

    // The league picker searches the served leagues
    let response = app
        .post("/sports-games/leagues/table")
        .acting_as(&bob)
        .json(json!({"search": "NBA"}))
        .await;
    response.assert_ok();
    let rows = response.json()["rows"].clone();
    let nba = rows
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["cells"]["abbreviation"] == "NBA")
        .map(|row| row["value"].as_str().unwrap_or_default().to_owned())
        .expect("the NBA");

    // Picks are kept for the next visit, less any Sports doesn't serve
    let picked = app
        .post("/sports-games/leagues")
        .acting_as(&bob)
        .json(json!({"league_ids": [nba, "nowhere/none"]}))
        .await;
    picked.assert_redirect();
    app.get("/sports-games")
        .acting_as(&bob)
        .with_cookies_from(&picked)
        .await
        .assert_inertia()
        .equals("league_ids", json!([nba]));
    app.get(format!("/sports-games/games?playlist={playlist}"))
        .acting_as(&bob)
        .with_cookies_from(&picked)
        .await
        .assert_ok()
        .assert_json(json!([]));

    // Clearing them all stays that way
    let cleared = app
        .post("/sports-games/leagues")
        .acting_as(&bob)
        .with_cookies_from(&picked)
        .json(json!({"league_ids": []}))
        .await;
    cleared.assert_redirect();
    app.get("/sports-games")
        .acting_as(&bob)
        .with_cookies_from(&cleared)
        .await
        .assert_inertia()
        .equals("league_ids", json!([]));
    Ok(())
}
