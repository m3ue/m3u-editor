//! An EPG's view page and a merged EPG's: their information, their header actions (Process
//! toasting for the page it stays on) and the guide viewer's channel values, for the owner only.

use app::jobs::ProcessEpgImport;
use app::models::User;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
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

async fn epg(user: &User, name: &str, values: Values) -> laravel::Result<i64> {
    db::table("epgs")
        .insert_get_id(
            values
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

#[laravel::test]
async fn shows_an_epgs_information_and_viewer(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let guide = epg(
        &alice,
        "Guide",
        Values::new().set("status", "completed").set("is_cached", true).set(
            "cache_meta",
            json!({
                "programme_date_range": {"min_date": "2026-12-10", "max_date": "2026-12-17"},
                "cache_version": "v2",
                "total_programmes": 1234,
            }),
        ),
    )
    .await?;
    channel(&alice, guide, "News", Values::new()).await?;
    channel(&alice, guide, "Sports", Values::new()).await?;
    let uuid: String = db::table("epgs")
        .filter(col("id").eq(guide))
        .value("uuid")
        .await?
        .or_abort(404)?;

    app.get(format!("/epgs/{guide}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("epgs/Show")
        .equals("epg.name", "Guide")
        .equals("epg.status", "Completed")
        .equals("epg.is_cached", true)
        .equals("epg.channel_count", 2)
        // No count on the row yet: the cache's total stands in
        .equals("epg.programme_count", 1234)
        .equals(
            "epg.cache_meta",
            json!([
                ["min_date", "2026-12-10"],
                ["max_date", "2026-12-17"],
                ["version", "v2"]
            ]),
        )
        .equals("epg.processing", false)
        .equals("epg.sd_progress", Value::Null)
        .equals("viewer.api_url", format!("/api/epg/{uuid}/data"))
        .equals("viewer.channel_url", "/epg-channels/{id}")
        .equals("actions.0.name", "process")
        .equals("actions.1.name", "actions")
        .equals("actions.1.children.0.name", "cache")
        .equals("actions.1.children.1.url", format!("/epgs/{uuid}/epg.xml"));
    Ok(())
}

#[laravel::test]
async fn processing_disables_process_and_generate_cache(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let guide = epg(
        &alice,
        "Guide",
        Values::new().set("status", "processing").set("progress", 42.5),
    )
    .await?;

    app.get(format!("/epgs/{guide}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("epg.processing", true)
        .equals("epg.progress", 42.5)
        .equals("epg.cache_meta.0.1", Value::Null)
        .equals("actions.0.disabled", true)
        .equals("actions.1.children.0.disabled", true);
    Ok(())
}

#[laravel::test]
async fn only_the_owner_views_an_epg_or_reads_its_channels(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let guide = epg(&alice, "Guide", Values::new()).await?;
    let merged = epg(&alice, "Merged", Values::new().set("is_merged", true)).await?;
    let news = channel(
        &alice,
        guide,
        "News",
        Values::new()
            .set("display_name", "News HD")
            .set("icon", "https://example.test/news.png")
            .set("display_name_custom", "My News"),
    )
    .await?;

    app.get(format!("/epgs/{guide}"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    // A merged EPG has its own page
    app.get(format!("/epgs/{merged}"))
        .acting_as(&alice)
        .await
        .assert_not_found();

    let values: Value = app
        .get(format!("/epg-channels/{news}/values"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .json();
    assert_eq!(
        values,
        json!({
            "icon_custom": null,
            "display_name_custom": "My News",
            "name_custom": null,
            "icon": "https://example.test/news.png",
            "display_name": "News HD",
            "name": "News",
        })
    );
    app.get(format!("/epg-channels/{news}/values"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn shows_a_merged_epg_with_its_cached_sources(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessEpgImport>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let cached = epg(&alice, "Cached", Values::new().set("is_cached", true)).await?;
    let fresh = epg(&alice, "Fresh", Values::new()).await?;
    let merged = epg(
        &alice,
        "Combined",
        Values::new()
            .set("is_merged", true)
            .set("status", "completed")
            .set("channel_count", 12)
            .set("programme_count", 340),
    )
    .await?;
    for (sort_order, source) in [cached, fresh].into_iter().enumerate() {
        db::table("merged_epg_epg")
            .insert(
                Values::new()
                    .set("merged_epg_id", merged)
                    .set("epg_id", source)
                    .set("sort_order", sort_order as i64),
            )
            .await?;
    }

    app.get(format!("/merged-epgs/{merged}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("merged-epgs/Show")
        .equals("epg.name", "Combined")
        .equals("epg.sources", json!({"total": 2, "cached": 1}))
        .equals("epg.channel_count", 12)
        .equals("epg.programme_count", 340)
        .equals("actions.0.name", "process")
        .equals("actions.0.url", format!("/merged-epgs/{merged}/process?from=view"))
        .equals("actions.1.children.0.name", "download");
    // Only merged EPGs, and only the owner's
    app.get(format!("/merged-epgs/{cached}"))
        .acting_as(&alice)
        .await
        .assert_not_found();
    app.get(format!("/merged-epgs/{merged}"))
        .acting_as(&bob)
        .await
        .assert_not_found();

    let response = app
        .post(format!("/merged-epgs/{merged}/process?from=view"))
        .acting_as(&alice)
        .from(&format!("/merged-epgs/{merged}"))
        .await;
    response.assert_redirect_to(format!("/merged-epgs/{merged}"));
    app.get(format!("/merged-epgs/{merged}"))
        .acting_as(&alice)
        .with_cookies_from(&response)
        .await
        .assert_inertia()
        .flash(
            "toast.description",
            "Merged EPG is being processed in the background. The view will update when complete.",
        );
    queue.assert_pushed::<ProcessEpgImport>();
    Ok(())
}

#[laravel::test]
async fn processing_from_the_view_page_says_the_view_updates(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<ProcessEpgImport>();
    let alice = user("alice@example.com").await?;
    let guide = epg(&alice, "Guide", Values::new().set("status", "completed")).await?;

    let response = app
        .post(format!("/epgs/{guide}/process?from=view"))
        .acting_as(&alice)
        .from(&format!("/epgs/{guide}"))
        .await;
    response.assert_redirect_to(format!("/epgs/{guide}"));
    app.get(format!("/epgs/{guide}"))
        .acting_as(&alice)
        .with_cookies_from(&response)
        .await
        .assert_inertia()
        .flash("toast.message", "EPG is processing")
        .flash(
            "toast.description",
            "EPG is being processed in the background. The view will update when complete.",
        );
    Ok(())
}
