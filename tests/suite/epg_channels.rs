//! EPG Channels: the user's EPG channels, their overrides (the edit form and the name cells),
//! and Find & Replace and its undo, scoped to the user.

use app::jobs::FindAndReplace;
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

async fn epg(user: &User, name: &str) -> laravel::Result<i64> {
    db::table("epgs")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("uuid", laravel::str::uuid())
                .set("user_id", user.id),
            "id",
        )
        .await
}

async fn channel(user: &User, epg_id: i64, name: &str, values: Values) -> laravel::Result<i64> {
    db::table("epg_channels")
        .insert_get_id(
            values
                .set("name", name)
                .set("channel_id", format!("{}.example", name.to_lowercase()))
                .set("epg_id", epg_id)
                .set("user_id", user.id),
            "id",
        )
        .await
}

async fn column(id: i64, name: &str) -> laravel::Result<Option<String>> {
    Ok(db::table("epg_channels")
        .filter(col("id").eq(id))
        .value::<Option<String>>(name)
        .await?
        .flatten())
}

#[laravel::test]
async fn users_list_their_own_epg_channels(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let guide = epg(&alice, "Guide").await?;
    let other = epg(&alice, "Other").await?;
    let news = channel(
        &alice,
        guide,
        "News",
        Values::new()
            .set("display_name", "News HD")
            .set("icon", "https://example.test/news.png")
            .set("icon_custom", "https://example.test/mine.png")
            .set("lang", "en"),
    )
    .await?;
    channel(&alice, other, "Sports", Values::new()).await?;
    let theirs = epg(&bob, "Bob's").await?;
    channel(&bob, theirs, "Theirs", Values::new()).await?;

    app.get("/epg-channels?sort=channel_id&direction=asc")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("epg-channels/Index")
        .equals("table.pagination.total", 2)
        .equals("table.rows.0.key", news.to_string())
        .equals("table.rows.0.cells.logo", "https://example.test/mine.png")
        .equals("table.rows.0.cells.epg", "Guide")
        .equals("table.rows.0.cells.lang", "en")
        .equals("table.rows.0.placeholders.name_custom", "News")
        .equals("table.rows.0.placeholders.display_name_custom", "News HD")
        .equals("table.rows.0.values.icon_custom", "https://example.test/mine.png")
        .equals("table.filters.0.options.0.label", "Guide");

    // Filtered by EPG, and searched by the provider's name
    app.get(format!("/epg-channels?epg={other}"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.cells.channel_id", "sports.example");
    app.get("/epg-channels?search=news")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1);
    Ok(())
}

#[laravel::test]
async fn users_edit_their_epg_channels_overrides(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let guide = epg(&alice, "Guide").await?;
    let news = channel(&alice, guide, "News", Values::new().set("name_custom", "Old")).await?;
    let theirs = epg(&bob, "Bob's").await?;
    let their_channel = channel(&bob, theirs, "Theirs", Values::new()).await?;

    app.put(format!("/epg-channels/{their_channel}"))
        .acting_as(&alice)
        .json(json!({"name_custom": "Mine"}))
        .await
        .assert_not_found();

    app.put(format!("/epg-channels/{news}"))
        .acting_as(&alice)
        .from("/epg-channels")
        .json(
            json!({"icon_custom": "https://example.test/icon.png", "display_name_custom": "News!", "name_custom": ""}),
        )
        .await
        .assert_redirect_to("/epg-channels");
    assert_eq!(
        column(news, "icon_custom").await?.as_deref(),
        Some("https://example.test/icon.png")
    );
    assert_eq!(column(news, "display_name_custom").await?.as_deref(), Some("News!"));
    // Blank goes back to the provider's value
    assert_eq!(column(news, "name_custom").await?, None);

    // A name cell saves only its own column
    app.put(format!("/epg-channels/{news}/cells"))
        .acting_as(&alice)
        .from("/epg-channels")
        .json(json!({"name_custom": "Cell"}))
        .await
        .assert_redirect_to("/epg-channels");
    assert_eq!(column(news, "name_custom").await?.as_deref(), Some("Cell"));
    assert_eq!(column(news, "display_name_custom").await?.as_deref(), Some("News!"));

    app.put(format!("/epg-channels/{news}/cells"))
        .acting_as(&alice)
        .from("/epg-channels")
        .json(json!({"name_custom": "x".repeat(256)}))
        .await
        .assert_invalid(&["name_custom"]);
    Ok(())
}

#[laravel::test]
async fn find_and_replace_is_scoped_to_the_users_channels(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<FindAndReplace>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let guide = epg(&alice, "Guide").await?;
    let news = channel(&alice, guide, "News", Values::new()).await?;
    let theirs = epg(&bob, "Bob's").await?;
    let their_channel = channel(&bob, theirs, "Theirs", Values::new()).await?;

    // Every EPG of the user's
    app.post("/epg-channels/find-replace")
        .acting_as(&alice)
        .from("/epg-channels")
        .json(json!({"all_epgs": true, "use_regex": false, "column": "name", "find_replace": "News", "replace_with": "Headlines"}))
        .await
        .assert_redirect_to("/epg-channels");
    queue.assert_pushed_where::<FindAndReplace>(|job| {
        job.options.target == "epg_channels"
            && !job.options.reset
            && job.options.scope.user_id == Some(alice.id)
            && job.options.scope.epg_id.is_none()
            && job.context["job"] == "App\\Jobs\\EpgChannelFindAndReplace"
    });

    // Another user's EPG isn't the user's to change
    app.post("/epg-channels/find-replace")
        .acting_as(&alice)
        .json(json!({"all_epgs": false, "epg": theirs.to_string(), "column": "name", "find_replace": "x"}))
        .await
        .assert_not_found();
    app.post("/epg-channels/find-replace")
        .acting_as(&alice)
        .from("/epg-channels")
        .json(json!({"all_epgs": false, "column": "name", "find_replace": "x"}))
        .await
        .assert_invalid(&["epg"]);
    app.post("/epg-channels/find-replace")
        .acting_as(&alice)
        .from("/epg-channels")
        .json(json!({"all_epgs": true, "column": "name", "find_replace": ""}))
        .await
        .assert_invalid(&["find_replace"]);

    // The selected channels, less another user's
    app.post("/epg-channels/find-replace-reset")
        .acting_as(&alice)
        .from("/epg-channels")
        .json(json!({"keys": [news.to_string(), their_channel.to_string()], "column": "icon"}))
        .await
        .assert_redirect_to("/epg-channels");
    queue.assert_pushed_where::<FindAndReplace>(|job| {
        job.options.reset
            && job.options.scope.ids == Some(vec![news])
            && job.context["job"] == "App\\Jobs\\EpgChannelFindAndReplaceReset"
    });
    queue.assert_pushed_times::<FindAndReplace>(2);
    Ok(())
}

#[laravel::test]
async fn an_all_epgs_find_and_replace_leaves_other_users_channels(_app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let guide = epg(&alice, "Guide").await?;
    let news = channel(&alice, guide, "News", Values::new()).await?;
    let theirs = epg(&bob, "Bob's").await?;
    let their_news = channel(&bob, theirs, "News", Values::new()).await?;

    let options: app::playlist::find_replace::Options = serde_json::from_value(json!({
        "target": "epg_channels",
        "column": "name",
        "find_replace": "News",
        "replace_with": "Headlines",
        "scope": {"user_id": alice.id},
    }))
    .expect("options");
    app::playlist::find_replace::run(&options, &laravel::time::tz::TimeZone::UTC)
        .await
        .expect("the run");
    assert_eq!(column(news, "name_custom").await?.as_deref(), Some("Headlines"));
    assert_eq!(column(their_news, "name_custom").await?, None);
    Ok(())
}
