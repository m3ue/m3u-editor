//! Merged EPGs: EPGs joining several of the user's EPGs in priority order, created and edited
//! from the list, with its actions.

use app::jobs::ProcessEpgImport;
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

async fn merge(merged: i64, sources: &[i64]) -> laravel::Result<()> {
    for (index, source) in sources.iter().enumerate() {
        db::table("merged_epg_epg")
            .insert(
                Values::new()
                    .set("merged_epg_id", merged)
                    .set("epg_id", *source)
                    .set("sort_order", index as i64),
            )
            .await?;
    }
    Ok(())
}

async fn sources(merged: i64) -> laravel::Result<Vec<i64>> {
    db::table("merged_epg_epg")
        .filter(col("merged_epg_id").eq(merged))
        .order_by(col("sort_order").asc())
        .pluck::<i64>("epg_id")
        .await
}

async fn column<T: laravel::db::Decode + Send + 'static>(epg_id: i64, name: &str) -> laravel::Result<T> {
    db::table("epgs")
        .filter(col("id").eq(epg_id))
        .value::<T>(name)
        .await?
        .or_abort(404)
}

#[laravel::test]
async fn users_list_their_own_merged_epgs(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let first = epg(&alice, "First", Values::new()).await?;
    let second = epg(&alice, "Second", Values::new()).await?;
    let merged = epg(
        &alice,
        "Combined",
        Values::new()
            .set("is_merged", true)
            .set("status", "completed")
            .set("channel_count", 7)
            .set("auto_sync", false),
    )
    .await?;
    merge(merged, &[second, first]).await?;
    epg(&bob, "Bob's", Values::new().set("is_merged", true)).await?;

    let uuid: laravel::str::Uuid = column(merged, "uuid").await?;
    app.get("/merged-epgs")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("merged-epgs/Index")
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.cells.name", "Combined")
        .equals("table.rows.0.cells.source_epgs_count", 2)
        .equals("table.rows.0.cells.channel_count", 7)
        .equals("table.rows.0.cells.status", "Completed")
        .equals("table.rows.0.cells.sync_interval", "N/A")
        .equals("table.rows.0.urls.download", format!("/epgs/{uuid}/epg.xml"))
        .equals(
            "table.rows.0.values.source_epgs",
            json!([second.to_string(), first.to_string()]),
        )
        .equals("table.header_actions.0.fields.1.input.options.0.label", "First")
        .equals("table.header_actions.0.fields.1.input.options.1.label", "Second")
        .equals("table.header_actions.0.fields.1.input.reorderable", true);
    Ok(())
}

#[laravel::test]
async fn creating_a_merged_epg_ranks_its_sources_and_imports_it(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessEpgImport>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let first = epg(&alice, "First", Values::new()).await?;
    let second = epg(&alice, "Second", Values::new()).await?;
    let theirs = epg(&bob, "Bob's", Values::new()).await?;

    // Two of the user's own are needed
    app.post("/merged-epgs")
        .acting_as(&alice)
        .from("/merged-epgs")
        .json(json!({"name": "", "source_epgs": [first.to_string()], "auto_sync": true}))
        .await
        .assert_invalid(&["name", "source_epgs"]);
    app.post("/merged-epgs")
        .acting_as(&alice)
        .from("/merged-epgs")
        .json(json!({"name": "Combined", "source_epgs": [first.to_string(), theirs.to_string()]}))
        .await
        .assert_invalid(&["source_epgs"]);
    app.post("/merged-epgs")
        .acting_as(&alice)
        .from("/merged-epgs")
        .json(json!({"name": "Combined", "source_epgs": ["1"], "sync_interval": "nope", "auto_sync": true}))
        .await
        .assert_invalid(&["sync_interval"]);

    app.post("/merged-epgs")
        .acting_as(&alice)
        .from("/merged-epgs")
        .json(json!({
            "name": "Combined",
            "source_epgs": [second.to_string(), first.to_string(), second.to_string()],
            "auto_sync": true,
            "sync_interval": "",
        }))
        .await
        .assert_redirect_to("/merged-epgs");

    let merged: i64 = db::table("epgs")
        .filter(col("name").eq("Combined"))
        .value::<i64>("id")
        .await?
        .or_abort(404)?;
    assert!(column::<bool>(merged, "is_merged").await?);
    assert_eq!(column::<i64>(merged, "user_id").await?, alice.id);
    assert_eq!(column::<String>(merged, "sync_interval").await?, "0 */6 * * *");
    assert_eq!(column::<String>(merged, "source_type").await?, "url");
    assert_eq!(sources(merged).await?, vec![second, first]);
    queue.assert_pushed_times::<ProcessEpgImport>(1);
    queue.assert_pushed_where::<ProcessEpgImport>(|job| job.epg_id == merged && job.force);
    Ok(())
}

#[laravel::test]
async fn editing_a_merged_epg_reorders_its_sources(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessEpgImport>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let first = epg(&alice, "First", Values::new()).await?;
    let second = epg(&alice, "Second", Values::new()).await?;
    let third = epg(&alice, "Third", Values::new()).await?;
    let merged = epg(
        &alice,
        "Combined",
        Values::new().set("is_merged", true).set("sync_interval", "0 1 * * *"),
    )
    .await?;
    merge(merged, &[first, second]).await?;
    let others = epg(&bob, "Bob's", Values::new().set("is_merged", true)).await?;

    app.put(format!("/merged-epgs/{others}"))
        .acting_as(&alice)
        .json(json!({"name": "Mine", "source_epgs": [first.to_string(), second.to_string()]}))
        .await
        .assert_not_found();
    // A plain EPG isn't edited here
    app.put(format!("/merged-epgs/{first}"))
        .acting_as(&alice)
        .json(json!({"name": "Mine", "source_epgs": [second.to_string(), third.to_string()]}))
        .await
        .assert_not_found();

    app.put(format!("/merged-epgs/{merged}"))
        .acting_as(&alice)
        .from("/merged-epgs")
        .json(json!({
            "name": "Renamed",
            "source_epgs": [third.to_string(), first.to_string()],
            "auto_sync": false,
        }))
        .await
        .assert_redirect_to("/merged-epgs");

    assert_eq!(column::<String>(merged, "name").await?, "Renamed");
    assert!(!column::<bool>(merged, "auto_sync").await?);
    // The hidden schedule keeps its value
    assert_eq!(column::<String>(merged, "sync_interval").await?, "0 1 * * *");
    assert_eq!(sources(merged).await?, vec![third, first]);
    queue.assert_nothing_pushed();
    Ok(())
}

#[laravel::test]
async fn merged_epg_actions_stay_on_merged_epgs(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessEpgImport>();
    let alice = user("alice@example.com").await?;
    let plain = epg(&alice, "Plain", Values::new()).await?;
    let merged = epg(&alice, "Combined", Values::new().set("is_merged", true)).await?;
    let syncing = epg(
        &alice,
        "Syncing",
        Values::new().set("is_merged", true).set("status", "processing"),
    )
    .await?;

    app.post(format!("/merged-epgs/{plain}/process"))
        .acting_as(&alice)
        .await
        .assert_not_found();
    app.post("/merged-epgs/process")
        .acting_as(&alice)
        .from("/merged-epgs")
        .json(json!({"keys": [plain.to_string(), merged.to_string(), syncing.to_string()]}))
        .await
        .assert_redirect_to("/merged-epgs");
    queue.assert_pushed_times::<ProcessEpgImport>(1);
    queue.assert_pushed_where::<ProcessEpgImport>(|job| job.epg_id == merged && job.force);

    app.put(format!("/merged-epgs/{merged}/flags"))
        .acting_as(&alice)
        .from("/merged-epgs")
        .json(json!({"auto_sync": false}))
        .await
        .assert_redirect_to("/merged-epgs");
    assert!(!column::<bool>(merged, "auto_sync").await?);

    // Processing ones are kept, so it's reset first
    app.post(format!("/merged-epgs/{merged}/reset"))
        .acting_as(&alice)
        .from("/merged-epgs")
        .await
        .assert_redirect_to("/merged-epgs");
    assert_eq!(column::<String>(merged, "status").await?, "pending");

    app.delete("/merged-epgs")
        .acting_as(&alice)
        .from("/merged-epgs")
        .json(json!({"keys": [plain.to_string(), merged.to_string(), syncing.to_string()]}))
        .await
        .assert_redirect_to("/merged-epgs");
    let left: Vec<i64> = db::table("epgs").order_by(col("id").asc()).pluck::<i64>("id").await?;
    assert_eq!(left, vec![plain, syncing]);
    Ok(())
}
