//! Bouquets: the list, the create and edit pages with their pickers, the per-target unique
//! name, Clean up missing and the deletes.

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

async fn source_group(playlist_id: i64, name: &str, kind: &str) -> laravel::Result<()> {
    db::table("source_groups")
        .insert(
            Values::new()
                .set("name", name)
                .set("playlist_id", playlist_id)
                .set("type", kind),
        )
        .await?;
    Ok(())
}

async fn selections(id: i64) -> laravel::Result<Value> {
    Ok(db::table("bouquets")
        .filter(col("id").eq(id))
        .value::<Value>("group_selections")
        .await?
        .unwrap_or(Value::Null))
}

#[laravel::test]
async fn a_bouquet_is_created_edited_cleaned_up_and_deleted(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let mine = playlist(&alice, "Mine").await?;
    let theirs = playlist(&bob, "Theirs").await?;
    source_group(mine, "Sports", "live").await?;
    source_group(mine, "News", "live").await?;
    source_group(mine, "Movies", "vod").await?;

    app.get("/aliases/bouquets/create")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("bouquets/Edit")
        .equals("form.values.kind", "allow")
        .equals("form.values.target_type", "playlist");

    // Someone else's playlist is refused
    let base = json!({"name": "Sports pack", "kind": "allow", "target_type": "playlist"});
    let mut invalid = base.clone();
    invalid["target_id"] = json!(theirs.to_string());
    app.post("/aliases/bouquets")
        .acting_as(&alice)
        .json(invalid)
        .await
        .assert_invalid(&["target_id"]);

    let mut valid = base.clone();
    valid["target_id"] = json!(mine.to_string());
    app.post("/aliases/bouquets")
        .acting_as(&alice)
        .json(valid.clone())
        .await
        .assert_redirect();
    let id: i64 = db::table("bouquets")
        .filter(col("user_id").eq(alice.id))
        .value("id")
        .await?
        .or_abort(404)?;
    assert_eq!(
        db::table("bouquets")
            .filter(col("id").eq(id))
            .value::<i64>("playlist_id")
            .await?,
        Some(mine)
    );

    // The name is unique per playlist
    app.post("/aliases/bouquets")
        .acting_as(&alice)
        .json(valid)
        .await
        .assert_invalid(&["name"]);

    // The pickers list the target's groups
    app.get(format!("/aliases/bouquets/{id}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("bouquets/Edit")
        .equals("form.values.selected_groups", json!([]))
        .equals("form.values.auto_include_new_live", false);
    let rows = app
        .post(format!("/aliases/bouquets/{id}/picker/live"))
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_ok()
        .json();
    assert_eq!(rows["total"], json!(2));
    app.post(format!("/aliases/bouquets/{id}/picker/live"))
        .acting_as(&bob)
        .json(json!({}))
        .await
        .assert_status(404);

    // Saving keeps only what the target offers; a bad pattern is refused
    app.put(format!("/aliases/bouquets/{id}"))
        .acting_as(&alice)
        .json(json!({
            "name": "Sports pack",
            "kind": "block",
            "auto_include_new_live": true,
            "auto_include_live_patterns": ["(unclosed"],
        }))
        .await
        .assert_invalid(&["auto_include_live_patterns"]);
    app.put(format!("/aliases/bouquets/{id}"))
        .acting_as(&alice)
        .json(json!({
            "name": "Sports pack",
            "kind": "block",
            "selected_groups": ["Sports", "Nowhere"],
            "selected_vod_groups": ["Movies"],
            "auto_include_new_live": true,
            "auto_include_live_patterns": ["^FR\\|"],
        }))
        .await
        .assert_redirect();
    let saved = selections(id).await?;
    assert_eq!(saved["selected_groups"], json!(["Sports"]));
    assert_eq!(saved["selected_vod_groups"], json!(["Movies"]));
    assert_eq!(
        db::table("bouquets")
            .filter(col("id").eq(id))
            .value::<String>("kind")
            .await?,
        Some("block".to_owned())
    );
    assert_eq!(
        db::table("bouquets")
            .filter(col("id").eq(id))
            .value::<Value>("auto_include_live_patterns")
            .await?,
        Some(json!(["^FR\\|"]))
    );

    // A group the provider dropped shows as missing, and Clean up missing removes it
    db::table("source_groups")
        .filter(col("playlist_id").eq(mine) & col("name").eq("Movies"))
        .delete()
        .await?;
    app.get(format!("/aliases/bouquets/{id}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .has("form.tabs.0.sections.2.fields.0");
    app.get("/aliases/bouquets")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("bouquets/Index")
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.selection_counts", "1 / 1 / 0")
        .equals(
            "table.rows.0.actions",
            serde_json::json!(["delete", "edit", "clean_up"]),
        );
    app.get("/aliases/bouquets")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .has_count("table.rows", 0);
    app.post(format!("/aliases/bouquets/{id}/clean-up"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    assert_eq!(selections(id).await?["selected_vod_groups"], json!([]));
    assert_eq!(selections(id).await?["selected_groups"], json!(["Sports"]));

    // Only the owner deletes it
    app.delete(format!("/aliases/bouquets/{id}"))
        .acting_as(&bob)
        .await
        .assert_status(404);
    app.delete("/aliases/bouquets")
        .acting_as(&alice)
        .json(json!({"keys": [id.to_string()]}))
        .await
        .assert_redirect();
    assert!(!db::table("bouquets").filter(col("id").eq(id)).exists().await?);
    Ok(())
}
