//! Playlist Aliases: the list with its filtered counts, the create and edit form with its
//! providers, the Channel Filter tab (pickers, custom picks, live order, bouquets, a merged
//! alias's pairs, and the reset on a new target), Duplicate and the delete.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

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

async fn playlist(owner: &User, name: &str, xtream_url: Option<&str>) -> laravel::Result<i64> {
    let mut values = Values::new()
        .set("name", name)
        .set("uuid", laravel::str::uuid().to_string())
        .set("user_id", owner.id);
    if let Some(url) = xtream_url {
        values = values.set("xtream_config", json!({"url": url, "username": "u", "password": "p"}));
    }
    db::table("playlists").insert_get_id(values, "id").await
}

async fn source_group(playlist_id: i64, name: &str) -> laravel::Result<()> {
    db::table("source_groups")
        .insert(
            Values::new()
                .set("name", name)
                .set("playlist_id", playlist_id)
                .set("type", "live"),
        )
        .await?;
    Ok(())
}

async fn channel(owner: &User, playlist_id: i64, group: &str) -> laravel::Result<()> {
    db::table("channels")
        .insert(
            Values::new()
                .set("name", group)
                .set("title", group)
                .set("group", group)
                .set("group_internal", group)
                .set("playlist_id", playlist_id)
                .set("user_id", owner.id)
                .set("is_vod", false)
                .set("enabled", true),
        )
        .await?;
    Ok(())
}

async fn alias(owner: &User, playlist_id: i64, group_filter: Value) -> laravel::Result<i64> {
    db::table("playlist_aliases")
        .insert_get_id(
            Values::new()
                .set("name", "Alias")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", owner.id)
                .set("playlist_id", playlist_id)
                .set(
                    "xtream_config",
                    json!([{"url": "http://provider.test", "username": "a", "password": "b"}]),
                )
                .set("group_filter", group_filter),
            "id",
        )
        .await
}

fn provider() -> Value {
    json!([{"url": "http://provider.test", "username": "alias", "password": "secret", "replace_url_enabled": false, "replace_url": ""}])
}

#[laravel::test]
async fn an_alias_is_created_edited_duplicated_and_deleted(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let mine = playlist(&alice, "Mine", Some("http://provider.test/")).await?;
    let theirs = playlist(&bob, "Theirs", None).await?;

    app.get("/aliases/create")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("aliases/Edit")
        .equals("form.values.source_type", "playlist")
        .equals("form.values.inherit_dns_failover", true);

    // The source playlist's provider URL fills the providers
    app.post("/aliases/provider-urls")
        .acting_as(&alice)
        .json(json!({"source_type": "playlist", "source_id": mine.to_string()}))
        .await
        .assert_redirect();

    let base = json!({
        "name": "Family",
        "user_agent": "VLC",
        "source_type": "playlist",
        "source_id": theirs.to_string(),
        "xtream_config": provider(),
        "streams": 0,
        "available_streams": 0,
    });
    // Someone else's playlist, two providers for a standard playlist, and missing credentials
    app.post("/aliases")
        .acting_as(&alice)
        .json(base.clone())
        .await
        .assert_invalid(&["source_id"]);
    let mut invalid = base.clone();
    invalid["source_id"] = json!(mine.to_string());
    invalid["xtream_config"] = json!([
        {"url": "http://one.test", "username": "a", "password": "b"},
        {"url": "http://two.test", "username": "", "password": ""},
    ]);
    app.post("/aliases")
        .acting_as(&alice)
        .json(invalid)
        .await
        .assert_invalid(&["xtream_config", "xtream_config.1.username", "xtream_config.1.password"]);

    let mut valid = base.clone();
    valid["source_id"] = json!(mine.to_string());
    valid["expires_at"] = json!("2030-01-02T03:04");
    app.post("/aliases")
        .acting_as(&alice)
        .json(valid)
        .await
        .assert_redirect();
    let id: i64 = db::table("playlist_aliases")
        .filter(col("user_id").eq(alice.id))
        .value("id")
        .await?
        .or_abort(404)?;
    let (playlist_id, config): (Option<i64>, Option<Value>) = db::table("playlist_aliases")
        .select(["playlist_id", "xtream_config"])
        .filter(col("id").eq(id))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(playlist_id, Some(mine));
    assert_eq!(
        config,
        Some(
            json!([{"url": "http://provider.test", "username": "alias", "password": "secret", "replace_url_enabled": false, "replace_url": null}])
        )
    );

    app.get(format!("/aliases/{id}/edit"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    app.get(format!("/aliases/{id}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.name", "Family")
        .equals("form.values.source_id", mine.to_string())
        .equals("form.values.expires_at", "2030-01-02T03:04")
        .equals("form.tabs.3.name", "channel_filter");

    // A replacement URL makes the credentials optional, but then as a pair
    app.put(format!("/aliases/{id}"))
        .acting_as(&alice)
        .json(json!({"xtream_config": [{"url": "http://provider.test", "username": "", "password": "x", "replace_url_enabled": true, "replace_url": "http://vpn.test"}]}))
        .await
        .assert_invalid(&["xtream_config.0.username"]);
    app.put(format!("/aliases/{id}"))
        .acting_as(&alice)
        .json(json!({"m3u_url_template": "pipe://wrap.sh"}))
        .await
        .assert_invalid(&["m3u_url_template"]);
    app.put(format!("/aliases/{id}"))
        .acting_as(&alice)
        .json(json!({"name": "Kids", "xtream_config": [{"url": "http://provider.test", "username": "", "password": "", "replace_url_enabled": true, "replace_url": "http://vpn.test"}]}))
        .await
        .assert_redirect();
    let name: Option<String> = db::table("playlist_aliases")
        .filter(col("id").eq(id))
        .value("name")
        .await?;
    assert_eq!(name.as_deref(), Some("Kids"));

    app.post(format!("/aliases/{id}/duplicate"))
        .acting_as(&alice)
        .json(json!({"name": "Kids (Copy)"}))
        .await
        .assert_redirect();
    assert_eq!(
        db::table("playlist_aliases")
            .filter(col("name").eq("Kids (Copy)") & col("playlist_id").eq(mine))
            .count()
            .await?,
        1
    );

    app.delete(format!("/aliases/{id}?to=index"))
        .acting_as(&alice)
        .await
        .assert_redirect_to("/aliases");
    assert_eq!(db::table("playlist_aliases").filter(col("id").eq(id)).count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn the_channel_filter_saves_picks_order_and_bouquets(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let mine = playlist(&alice, "Mine", None).await?;
    let other = playlist(&alice, "Other", None).await?;
    for name in ["News", "Sports", "Movies"] {
        source_group(mine, name).await?;
        channel(&alice, mine, name).await?;
    }
    // A group of the user's own, which the provider didn't supply
    db::table("groups")
        .insert(
            Values::new()
                .set("name", "Mine Only")
                .set("name_internal", "Mine Only")
                .set("user_id", alice.id)
                .set("playlist_id", mine)
                .set("type", "live")
                .set("custom", true),
        )
        .await?;
    let bouquet: i64 = db::table("bouquets")
        .insert_get_id(
            Values::new()
                .set("name", "Kids")
                .set("user_id", alice.id)
                .set("playlist_id", mine)
                .set("group_selections", json!({"selected_groups": ["Movies"]})),
            "id",
        )
        .await?;
    let id = alias(&alice, mine, json!({"selected_groups": ["News"], "keep": 1})).await?;

    // The list counts what the filter lets through
    app.get("/aliases")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("aliases/Index")
        .equals("table.rows.0.descriptions.live_count", "Enabled: 1")
        .equals("table.rows.0.cells.alias_of", "Mine (Playlist)");

    app.post(format!("/aliases/{id}/filter/live"))
        .acting_as(&alice)
        .json(json!({"search": "port"}))
        .await
        .assert_ok()
        .assert_json_path("total", 1)
        .assert_json_path("rows.0.value", "Sports");
    app.get(format!("/aliases/{id}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.selected_groups", json!(["News"]))
        .equals("form.values.custom_group_picks_selected_groups", json!([]));

    app.put(format!("/aliases/{id}"))
        .acting_as(&alice)
        .json(json!({
            "bouquets": [bouquet.to_string()],
            "selected_groups": ["Sports", "News", "Nope"],
            "custom_group_picks_selected_groups": ["Mine Only"],
            "sort_live_groups_custom": true,
            "live_group_order": ["News"],
        }))
        .await
        .assert_redirect();
    let filter: Option<Value> = db::table("playlist_aliases")
        .filter(col("id").eq(id))
        .value("group_filter")
        .await?;
    let filter = filter.unwrap_or_default();
    assert_eq!(filter["selected_groups"], json!(["Sports", "News", "Mine Only"]));
    assert_eq!(filter["sort_live_groups_custom"], json!(true));
    assert_eq!(filter["keep"], json!(1));
    // The kept order first, then the new groups (and the bouquet's) after it
    let order = filter["live_group_order"].as_array().cloned().unwrap_or_default();
    assert_eq!(order.first(), Some(&json!("News")));
    assert_eq!(order.len(), 4);
    assert_eq!(
        db::table("bouquet_playlist_alias")
            .filter(col("playlist_alias_id").eq(id))
            .count()
            .await?,
        1
    );

    // Another target clears the filter and the bouquets
    app.put(format!("/aliases/{id}"))
        .acting_as(&alice)
        .json(json!({"source_type": "playlist", "source_id": other.to_string(), "selected_groups": ["News"]}))
        .await
        .assert_redirect();
    let filter: Option<Value> = db::table("playlist_aliases")
        .filter(col("id").eq(id))
        .value("group_filter")
        .await?;
    assert_eq!(filter.unwrap_or_default()["selected_groups"], json!([]));
    assert_eq!(
        db::table("bouquet_playlist_alias")
            .filter(col("playlist_alias_id").eq(id))
            .count()
            .await?,
        0
    );
    Ok(())
}

#[laravel::test]
async fn a_merged_alias_stores_its_picks_per_source(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let first = playlist(&alice, "First", None).await?;
    let second = playlist(&alice, "Second", None).await?;
    source_group(first, "News").await?;
    source_group(second, "News").await?;
    let merged: i64 = db::table("merged_playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Merged")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", alice.id),
            "id",
        )
        .await?;
    for playlist_id in [first, second] {
        db::table("merged_playlist_playlist")
            .insert(
                Values::new()
                    .set("merged_playlist_id", merged)
                    .set("playlist_id", playlist_id),
            )
            .await?;
    }
    let id: i64 = db::table("playlist_aliases")
        .insert_get_id(
            Values::new()
                .set("name", "Alias")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", alice.id)
                .set("merged_playlist_id", merged)
                .set(
                    "group_filter",
                    json!({"selected_groups": [{"playlist_id": second, "name": "News"}]}),
                ),
            "id",
        )
        .await?;

    app.post(format!("/aliases/{id}/filter/live"))
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_ok()
        .assert_json_path("total", 2)
        .assert_json_path("rows.0.label", "News (First)");
    app.get(format!("/aliases/{id}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.selected_groups", json!([format!("{second}:News")]));
    app.put(format!("/aliases/{id}"))
        .acting_as(&alice)
        .json(json!({"selected_groups": [format!("{first}:News")]}))
        .await
        .assert_redirect();
    let filter: Option<Value> = db::table("playlist_aliases")
        .filter(col("id").eq(id))
        .value("group_filter")
        .await?;
    assert_eq!(
        filter.unwrap_or_default()["selected_groups"],
        json!([{"playlist_id": first, "name": "News"}])
    );
    Ok(())
}

#[laravel::test]
async fn an_alias_has_a_view_page_and_makes_bouquets_from_its_select(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let mine = playlist(&alice, "Mine", None).await?;
    let id = alias(&alice, mine, json!({})).await?;

    app.get(format!("/aliases/{id}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("playlists/Show")
        .equals("title", "Alias")
        .has_count("stats", 0)
        .equals("actions.0.url", format!("/aliases/{id}/edit"));
    app.get(format!("/aliases/{id}"))
        .acting_as(&bob)
        .await
        .assert_not_found();

    // The bouquets select offers to create one, on the alias's target
    app.get(format!("/aliases/{id}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok();
    app.post(format!("/aliases/{id}/bouquets"))
        .acting_as(&alice)
        .json(json!({"name": ""}))
        .await
        .assert_unprocessable();
    app.post(format!("/aliases/{id}/bouquets"))
        .acting_as(&bob)
        .json(json!({"name": "Theirs"}))
        .await
        .assert_not_found();
    let response = app
        .post(format!("/aliases/{id}/bouquets"))
        .acting_as(&alice)
        .json(json!({"name": "Kids", "description": " "}))
        .await;
    let kids = || db::table("bouquets").filter(col("name").eq("Kids") & col("user_id").eq(alice.id));
    let bouquet: i64 = kids().value("id").await?.expect("the bouquet");
    let target: Option<i64> = kids().value("playlist_id").await?;
    let no_description = kids().filter(col("description").is_null()).exists().await?;
    response
        .assert_ok()
        .assert_json_path("option.value", bouquet.to_string())
        .assert_json_path("option.label", "Kids")
        .assert_json_path("title", "Bouquet created");
    assert_eq!(target, Some(mine));
    assert!(no_description);
    Ok(())
}

#[laravel::test]
async fn the_create_wizard_checks_a_step_before_moving_on(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let mine = playlist(&alice, "Mine", Some("http://provider.test/")).await?;
    let step = |only: &str, body: Value| {
        app.post("/aliases")
            .acting_as(&alice)
            .header("Precognition", "true")
            .header("Precognition-Validate-Only", only)
            .json(body)
    };

    // The source step: a playlist picked (the select offers only the user's own, which the save
    // checks), and only the step's fields answer
    step(
        "source_type,source_id",
        json!({"source_type": "playlist", "source_id": ""}),
    )
    .await
    .assert_invalid(&["source_id"])
    .assert_valid(&["name"]);
    step(
        "source_type,source_id",
        json!({"source_type": "playlist", "source_id": mine.to_string()}),
    )
    .await
    .assert_successful_precognition();
    // The providers step: none, or more than one for a standard playlist
    let providers = "source_type,xtream_config,xtream_config.*,xtream_config.*.*";
    step(providers, json!({"source_type": "playlist", "xtream_config": []}))
        .await
        .assert_invalid(&["xtream_config"]);
    step(
        providers,
        json!({"source_type": "playlist", "xtream_config": [
            {"url": "http://one.test", "username": "a", "password": "b"},
            {"url": "http://two.test", "username": "c", "password": "d"},
        ]}),
    )
    .await
    .assert_invalid(&["xtream_config"]);
    step(
        providers,
        json!({"source_type": "playlist", "xtream_config": provider()}),
    )
    .await
    .assert_successful_precognition();

    // Nothing is saved
    assert!(
        !db::table("playlist_aliases")
            .filter(col("user_id").eq(alice.id))
            .exists()
            .await?
    );
    Ok(())
}
