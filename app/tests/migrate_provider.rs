//! A source's Migrate Provider page: the preview's rows, changing a match, and applying it.

use app::jobs::CopyAttributesToPlaylist;
use app::models::User;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::json;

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

async fn playlist(user: &User, name: &str, values: Values) -> laravel::Result<i64> {
    db::table("playlists")
        .insert_get_id(
            values
                .set("name", name)
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user.id),
            "id",
        )
        .await
}

async fn channel(user: &User, playlist_id: i64, name: &str, stream_id: &str, values: Values) -> laravel::Result<i64> {
    db::table("channels")
        .insert_get_id(
            values
                .set("name", name)
                .set("stream_id", stream_id)
                .set("user_id", user.id)
                .set("playlist_id", playlist_id)
                .set("is_vod", false)
                .set("enabled", true)
                .set("updated_at", laravel::now()),
            "id",
        )
        .await
}

/// `pageFixture()`: the expired source and the working target, both with "Zee TV".
struct Fixture {
    source: i64,
    target: i64,
    source_zee: i64,
    target_zee: i64,
}

async fn fixture(user: &User) -> laravel::Result<Fixture> {
    let source = playlist(user, "Expired", Values::new()).await?;
    let target = playlist(user, "Working", Values::new()).await?;
    let source_zee = channel(
        user,
        source,
        "Zee TV",
        "945",
        Values::new().set("group", "Entertainment"),
    )
    .await?;
    let target_zee = channel(user, target, "Zee TV", "117225", Values::new().set("enabled", false)).await?;
    Ok(Fixture {
        source,
        target,
        source_zee,
        target_zee,
    })
}

#[derive(db::FromRow)]
struct PlanRow {
    id: i64,
    matched_target_channel_id: Option<i64>,
    bucket: String,
    include: bool,
    epg_status: String,
    epg_channel_id: Option<i64>,
    custom_playlist_names: Option<serde_json::Value>,
}

async fn plan_row(source_channel_id: i64) -> laravel::Result<PlanRow> {
    db::table("provider_migration_plan_rows")
        .filter(col("source_channel_id").eq(source_channel_id))
        .select([
            "id",
            "matched_target_channel_id",
            "bucket",
            "include",
            "epg_status",
            "epg_channel_id",
            "custom_playlist_names",
        ])
        .first()
        .await?
        .or_abort(404)
}

async fn plan_rows(source: i64) -> laravel::Result<u64> {
    db::table("provider_migration_plan_rows")
        .filter(col("source_playlist_id").eq(source))
        .count()
        .await
}

#[laravel::test]
async fn the_page_is_only_for_the_owners_own_sources(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let Fixture { source, .. } = fixture(&alice).await?;
    let network = playlist(&alice, "Network", Values::new().set("is_network_playlist", true)).await?;

    app.get(format!("/playlists/{source}/migrate-provider"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("sources/MigrateProvider")
        .equals("form.submit_label", "Build preview")
        .equals("table.pagination.total", 0);
    app.get(format!("/playlists/{source}/migrate-provider"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    app.get(format!("/playlists/{network}/migrate-provider"))
        .acting_as(&alice)
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn a_preview_is_built_reviewed_and_applied(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<CopyAttributesToPlaylist>();
    let alice = user("alice@example.com").await?;
    let Fixture {
        source,
        target,
        source_zee,
        target_zee,
    } = fixture(&alice).await?;
    // Another of the user's previews and anyone's stale one go when a preview is built
    let stale = |source_playlist_id: i64, age_hours: i64| {
        db::table("provider_migration_plan_rows").insert_get_id(
            Values::new()
                .set("session_key", laravel::str::uuid())
                .set("user_id", alice.id)
                .set("source_playlist_id", source_playlist_id)
                .set("target_playlist_id", 998)
                .set("source_channel_id", 1)
                .set("bucket", "matched")
                .set(
                    "created_at",
                    laravel::now() - laravel::time::SignedDuration::from_hours(age_hours),
                ),
            "id",
        )
    };
    let other_preview: i64 = stale(555, 0).await?;
    let custom: i64 = db::table("custom_playlists")
        .insert_get_id(
            Values::new()
                .set("name", "My Bouquet")
                .set("uuid", "bouquet-uuid")
                .set("user_id", alice.id),
            "id",
        )
        .await?;
    db::table("channel_custom_playlist")
        .insert(
            Values::new()
                .set("channel_id", source_zee)
                .set("custom_playlist_id", custom),
        )
        .await?;
    let tag: i64 = db::table("tags")
        .insert_get_id(
            Values::new()
                .set("name", json!({"en": "Favorites"}))
                .set("slug", json!({"en": "favorites"}))
                .set("type", "bouquet-uuid"),
            "id",
        )
        .await?;
    db::table("taggables")
        .insert(
            Values::new()
                .set("tag_id", tag)
                .set("taggable_type", "App\\Models\\Channel")
                .set("taggable_id", source_zee),
        )
        .await?;

    // The replacement and what's copied are needed
    app.post(format!("/playlists/{source}/migrate-provider/preview"))
        .acting_as(&alice)
        .json(json!({"target_playlist_id": "", "passes": [], "fields": []}))
        .await
        .assert_invalid(&["target_playlist_id", "passes", "fields"]);

    let built = app
        .post(format!("/playlists/{source}/migrate-provider/preview"))
        .acting_as(&alice)
        .json(json!({
            "target_playlist_id": target.to_string(),
            "passes": ["tvg_id", "name", "title"],
            "fields": ["enabled", "group", "channel"],
            "preserve_epg": false,
            "overwrite": true,
            "migrate_custom_playlists": true,
        }))
        .await;
    built.assert_redirect_to(format!("/playlists/{source}/migrate-provider"));
    app.get(format!("/playlists/{source}/migrate-provider"))
        .acting_as(&alice)
        .with_cookies_from(&built)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.submit_label", "Rebuild preview")
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.cells.bucket", "matched")
        .equals("table.header_actions.0.name", "apply");
    assert_eq!(plan_rows(source).await?, 1);
    assert!(
        !db::table("provider_migration_plan_rows")
            .filter(col("id").eq(other_preview))
            .exists()
            .await?
    );
    let row = plan_row(source_zee).await?;
    assert_eq!(row.matched_target_channel_id, Some(target_zee));
    assert!(row.include);
    assert_eq!(row.custom_playlist_names, Some(json!(["My Bouquet (Favorites)"])));

    // Excluding every row leaves nothing to migrate
    app.post(format!("/playlists/{source}/migrate-provider/exclude"))
        .acting_as(&alice)
        .with_cookies_from(&built)
        .json(json!({"keys": [row.id.to_string()]}))
        .await
        .assert_redirect();
    assert!(!plan_row(source_zee).await?.include);
    app.post(format!("/playlists/{source}/migrate-provider/apply"))
        .acting_as(&alice)
        .with_cookies_from(&built)
        .from(&format!("/playlists/{source}/migrate-provider"))
        .await
        .assert_redirect_to(format!("/playlists/{source}/migrate-provider"));
    queue.assert_nothing_pushed();

    app.post(format!("/playlists/{source}/migrate-provider/include"))
        .acting_as(&alice)
        .with_cookies_from(&built)
        .json(json!({"keys": [row.id.to_string()]}))
        .await
        .assert_redirect();
    app.post(format!("/playlists/{source}/migrate-provider/apply"))
        .acting_as(&alice)
        .with_cookies_from(&built)
        .await
        .assert_redirect_to(format!("/playlists/{source}"));
    queue.assert_pushed_where::<CopyAttributesToPlaylist>(|job| {
        let migration = job.options.migration.as_ref();
        job.options.source_id == source
            && job.options.target_id == target
            && migration.is_some_and(|migration| {
                migration.pairs.len() == 1
                    && migration.pairs[0].source_id == source_zee
                    && migration.pairs[0].target_id == target_zee
                    && migration.migrate_custom_playlists
            })
    });
    // The preview's rows go once it's applied
    assert_eq!(plan_rows(source).await?, 0);
    Ok(())
}

#[laravel::test]
async fn changing_a_match_keeps_matches_one_to_one_and_follows_the_epg(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let Fixture {
        source,
        target,
        source_zee,
        target_zee,
    } = fixture(&alice).await?;
    let epg: i64 = db::table("epgs")
        .insert_get_id(
            Values::new()
                .set("name", "Guide")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", alice.id),
            "id",
        )
        .await?;
    let epg_channel: i64 = db::table("epg_channels")
        .insert_get_id(
            Values::new()
                .set("name", "Docs")
                .set("channel_id", "docs.one")
                .set("epg_id", epg)
                .set("user_id", alice.id),
            "id",
        )
        .await?;
    // Names that don't match, so it starts unmatched
    let source_other = channel(
        &alice,
        source,
        "Documentary One",
        "777",
        Values::new().set("epg_channel_id", epg_channel),
    )
    .await?;
    let target_other = channel(&alice, target, "Something Else Entirely", "778", Values::new()).await?;

    let built = app
        .post(format!("/playlists/{source}/migrate-provider/preview"))
        .acting_as(&alice)
        .json(json!({
            "target_playlist_id": target.to_string(),
            "passes": ["tvg_id", "name", "title"],
            "fields": ["enabled"],
            "preserve_epg": true,
        }))
        .await;
    built.assert_redirect();
    let other = plan_row(source_other).await?;
    assert_eq!(
        (other.bucket.as_str(), other.epg_status.as_str()),
        ("unmatched", "none")
    );

    // A manual match gets its EPG proposal
    app.post(format!("/playlists/{source}/migrate-provider/rows/{}/match", other.id))
        .acting_as(&alice)
        .with_cookies_from(&built)
        .json(json!({"matched_target_channel_id": [target_other.to_string()]}))
        .await
        .assert_redirect();
    let other = plan_row(source_other).await?;
    assert_eq!(other.matched_target_channel_id, Some(target_other));
    assert_eq!((other.bucket.as_str(), other.epg_status.as_str()), ("matched", "ok"));
    assert_eq!(other.epg_channel_id, Some(epg_channel));

    // Taking Zee TV's replacement releases its row
    app.post(format!("/playlists/{source}/migrate-provider/rows/{}/match", other.id))
        .acting_as(&alice)
        .with_cookies_from(&built)
        .json(json!({"matched_target_channel_id": [target_zee.to_string()]}))
        .await
        .assert_redirect();
    let zee = plan_row(source_zee).await?;
    assert_eq!(zee.matched_target_channel_id, None);
    assert_eq!(zee.bucket, "unmatched");
    assert!(!zee.include);
    assert_eq!(
        plan_row(source_other).await?.matched_target_channel_id,
        Some(target_zee)
    );

    // Unmatching clears the proposal
    app.post(format!("/playlists/{source}/migrate-provider/rows/{}/match", other.id))
        .acting_as(&alice)
        .with_cookies_from(&built)
        .json(json!({"matched_target_channel_id": []}))
        .await
        .assert_redirect();
    let other = plan_row(source_other).await?;
    assert_eq!(other.matched_target_channel_id, None);
    assert_eq!((other.epg_status.as_str(), other.epg_channel_id), ("none", None));

    // The replacement's channels are searched by name
    app.get(format!(
        "/playlists/{source}/migrate-provider/target-channels?search=Something"
    ))
    .acting_as(&alice)
    .with_cookies_from(&built)
    .await
    .assert_ok()
    .assert_json_path("0.value", target_other.to_string());
    Ok(())
}
