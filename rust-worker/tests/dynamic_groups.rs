//! VOD and Series Dynamic Groups: the listings by playlist, the form that writes a rule into
//! its playlist's config and materializes its group, the group's page, and the delete that takes
//! the rule with it.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn user(email: &str, is_admin: bool) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", is_admin)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn playlist(owner: &User, name: &str) -> laravel::Result<i64> {
    db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", owner.id),
            "id",
        )
        .await
}

async fn group(owner: &User, playlist_id: i64, kind: &str, name: &str) -> laravel::Result<i64> {
    db::table("dynamic_groups")
        .insert_get_id(
            Values::new()
                .set("playlist_id", playlist_id)
                .set("user_id", owner.id)
                .set("type", kind)
                .set("source", "trending")
                .set("name", name),
            "id",
        )
        .await
}

async fn rules(playlist_id: i64) -> laravel::Result<Value> {
    Ok(db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .value::<Option<Value>>("dynamic_groups_config")
        .await?
        .flatten()
        .unwrap_or(Value::Null))
}

async fn tmdb_configured() -> laravel::Result<()> {
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "tmdb_api_key")
                    .set("payload", db::raw!("'\"key\"'::json")),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    Ok(())
}

#[laravel::test]
async fn the_listings_show_a_types_groups_by_playlist(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    let alice = user("alice@example.com", false).await?;
    let movies = playlist(&alice, "Movies").await?;
    let shows = playlist(&alice, "Shows").await?;
    group(&alice, movies, "vod", "Hot").await?;
    group(&alice, shows, "vod", "Popular").await?;
    group(&alice, shows, "series", "Binge").await?;
    let theirs = playlist(&admin, "Theirs").await?;
    group(&admin, theirs, "vod", "Admin's").await?;

    app.get("/vod-dynamic-groups")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("dynamic-groups/Index")
        .equals("table.pagination.total", 2)
        .equals("table.tabs.0.badge", 2)
        .equals("table.rows.0.cells.name", "Hot")
        .equals("table.rows.0.cells.source", "Trending");
    app.get(format!("/vod-dynamic-groups?activeTab={shows}"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.cells.name", "Popular");
    app.get("/series-dynamic-groups")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1);
    // An admin sees every user's groups
    app.get("/vod-dynamic-groups")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 3);
    Ok(())
}

#[laravel::test]
async fn the_form_writes_the_rule_and_materializes_its_group(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let alice = user("alice@example.com", false).await?;
    let movies = playlist(&alice, "Movies").await?;

    // Without TMDB there's nothing to create
    app.get("/vod-dynamic-groups/create")
        .acting_as(&alice)
        .await
        .assert_not_found();
    tmdb_configured().await?;
    app.get(format!("/vod-dynamic-groups/create?playlist={movies}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("dynamic-groups/Edit")
        .equals("form.values.type", "vod")
        .equals("form.values.playlist_id", movies.to_string());

    let rule = json!({
        "playlist_id": movies.to_string(),
        "type": "series",
        "enabled": true,
        "source": "trending",
        "time_window": "week",
        "pages": "3",
        "name": "  Hot  ",
    });
    app.post("/vod-dynamic-groups")
        .acting_as(&alice)
        .json(rule.clone())
        .await
        .assert_redirect();
    let id: i64 = db::table("dynamic_groups")
        .filter(col("playlist_id").eq(movies))
        .value("id")
        .await?
        .or_abort(404)?;
    let (kind, name): (String, String) = db::table("dynamic_groups")
        .select(["type", "name"])
        .filter(col("id").eq(id))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!((kind.as_str(), name.as_str()), ("vod", "Hot"));
    let config = rules(movies).await?;
    assert_eq!(config[0]["type"], "vod");
    assert_eq!(config[0]["name"], "Hot");
    assert_eq!(config[0]["tmdb_params"], json!({"time_window": "week", "pages": 3}));

    // A second rule with the same identity is refused
    app.post("/vod-dynamic-groups")
        .acting_as(&alice)
        .from("/vod-dynamic-groups/create")
        .json(rule)
        .await
        .assert_redirect_to("/vod-dynamic-groups/create");
    assert_eq!(rules(movies).await?.as_array().map(Vec::len), Some(1));

    // A rename keeps the row
    app.get(format!("/dynamic-groups/{id}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.name", "Hot")
        .equals("form.values.time_window", "week");
    app.put(format!("/dynamic-groups/{id}"))
        .acting_as(&alice)
        .json(json!({"type": "vod", "enabled": true, "source": "popular", "pages": "2", "name": "Popular now"}))
        .await
        .assert_redirect_to(format!("/dynamic-groups/{id}"));
    let renamed: (String, String) = db::table("dynamic_groups")
        .select(["source", "name"])
        .filter(col("id").eq(id))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(renamed, ("popular".to_owned(), "Popular now".to_owned()));
    let config = rules(movies).await?;
    assert_eq!(config.as_array().map(Vec::len), Some(1));
    assert_eq!(config[0]["tmdb_params"], json!({"pages": 2}));

    app.get(format!("/dynamic-groups/{id}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("dynamic-groups/Show")
        .equals("group.source", "Popular")
        .equals("members_label", "Movies");

    // Deleting it from its page takes its rule too, and goes back to its listing
    app.delete(format!("/dynamic-groups/{id}?from=view"))
        .acting_as(&alice)
        .await
        .assert_redirect_to(format!("/vod-dynamic-groups?activeTab={movies}"));
    assert_eq!(rules(movies).await?, json!([]));
    assert_eq!(db::table("dynamic_groups").count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn users_only_reach_their_own_groups(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", false).await?;
    let bob = user("bob@example.com", false).await?;
    let theirs = playlist(&bob, "Theirs").await?;
    let id = group(&bob, theirs, "vod", "Hot").await?;

    app.get(format!("/dynamic-groups/{id}"))
        .acting_as(&alice)
        .await
        .assert_not_found();
    app.delete(format!("/dynamic-groups/{id}"))
        .acting_as(&alice)
        .await
        .assert_not_found();
    // A group whose rule is gone can't be edited
    app.get(format!("/dynamic-groups/{id}/edit"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    Ok(())
}
