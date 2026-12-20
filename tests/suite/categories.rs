//! Categories: the playlist tabs, the counts, the inline cells and switch, merged categories,
//! the actions on a category's series, and the edit page.

use app::jobs::{FindAndReplace, ProcessSeriesMetadata, ReclassifyTmdbGenres, RunFollowUps};
use app::models::User;
use app::playlist::follow_ups::FollowUp;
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

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn playlist(user: &User, name: &str, values: Values) -> laravel::Result<i64> {
    insert(
        "playlists",
        values
            .set("name", name)
            .set("uuid", laravel::str::uuid())
            .set("user_id", user.id),
    )
    .await
}

async fn category(user: &User, playlist: i64, name: &str, values: Values) -> laravel::Result<i64> {
    insert(
        "categories",
        values
            .set("name", name)
            .set("name_internal", name)
            .set("user_id", user.id)
            .set("playlist_id", playlist),
    )
    .await
}

async fn series(user: &User, playlist: i64, category: i64, name: &str, values: Values) -> laravel::Result<i64> {
    insert(
        "series",
        values
            .set("name", name)
            .set("import_batch_no", "batch")
            .set("user_id", user.id)
            .set("playlist_id", playlist)
            .set("category_id", category),
    )
    .await
}

async fn column<T: laravel::db::Decode + Send + 'static>(table: &str, id: i64, name: &str) -> laravel::Result<T> {
    db::table(table)
        .filter(col("id").eq(id))
        .value::<T>(name)
        .await?
        .or_abort(404)
}

/// A category's merged parent (a nullable column).
async fn parent(id: i64) -> laravel::Result<Option<i64>> {
    Ok(db::table("categories")
        .filter(col("id").eq(id))
        .value::<Option<i64>>("parent_id")
        .await?
        .flatten())
}

/// A category row's menu actions, then `rest`.
fn menu(rest: &[&str]) -> Vec<String> {
    [
        "add_to_custom_playlist",
        "add_to_bouquet",
        "move",
        "sort_release_date",
        "reclassify_tmdb_genres",
        "process",
        "fetch_tmdb_ids",
        "sync",
        "enable",
        "disable",
    ]
    .iter()
    .chain(rest)
    .map(|name| (*name).to_owned())
    .collect()
}

#[laravel::test]
async fn lists_a_playlists_categories_with_their_counts(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let first = playlist(&alice, "A Provider", Values::new().set("auto_sort_categories", true)).await?;
    let second = playlist(&alice, "B Provider", Values::new().set("enable_series", true)).await?;
    let drama = category(&alice, first, "Drama", Values::new().set("sort_order", 1)).await?;
    let merged = category(
        &alice,
        first,
        "All Drama",
        Values::new().set("is_merged", true).set("sort_order", 2),
    )
    .await?;
    let crime = category(
        &alice,
        first,
        "Crime",
        Values::new().set("parent_id", merged).set("sort_order", 3),
    )
    .await?;
    category(&alice, second, "Comedy", Values::new()).await?;
    let theirs = playlist(&bob, "Bob's", Values::new()).await?;
    category(&bob, theirs, "Theirs", Values::new()).await?;
    series(&alice, first, drama, "One", Values::new().set("enabled", true)).await?;
    series(&alice, first, drama, "Two", Values::new()).await?;
    series(&alice, first, crime, "Three", Values::new().set("enabled", true)).await?;

    app.get("/categories")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("categories/Index")
        .equals("table.tabs.0.label", "A Provider")
        .equals("table.tabs.0.badge", 3)
        .equals("table.tabs.1.badge", 1)
        .equals("table.active_tab", first.to_string())
        .equals("table.pagination.total", 3)
        .equals("table.rows.0.key", drama.to_string())
        .equals("table.rows.0.cells.series_count", 2)
        .equals("table.rows.0.descriptions.series_count", "Enabled: 1")
        // Category Auto Sort keeps the provider's order
        .equals("table.rows.0.disabled", json!(["sort_order"]))
        .equals("table.rows.0.actions", json!(menu(&["edit"])))
        // A merged category counts its children's series
        .equals("table.rows.1.cells.series_count", 1)
        .equals("table.rows.1.cells.children_count", 1)
        .equals("table.rows.1.actions", json!(menu(&["edit", "manage_children"])))
        .equals("table.rows.1.values.children", json!([crime.to_string()]))
        .equals("table.rows.2.cells.parent", "All Drama");

    // "Enable new series" locks the switch on
    app.get(format!("/categories?activeTab={second}"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.rows.0.cells.enabled", true)
        .equals("table.rows.0.disabled", json!(["enabled"]));

    app.get("/categories?search=drama&is_merged=1")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.key", merged.to_string());
    Ok(())
}

#[laravel::test]
async fn editing_and_merging_categories(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let provider = playlist(&alice, "Provider", Values::new().set("auto_sort_categories", true)).await?;
    let other = playlist(&alice, "Other", Values::new()).await?;
    let drama = category(&alice, provider, "Drama", Values::new()).await?;
    let crime = category(&alice, provider, "Crime", Values::new()).await?;
    let elsewhere = category(&alice, other, "Elsewhere", Values::new()).await?;

    // A cleared name goes back to the provider's; Category Auto Sort locks the order
    db::table("categories")
        .filter(col("id").eq(drama))
        .update(Values::new().set("name", "Renamed"))
        .await?;
    app.put(format!("/categories/{drama}/cells"))
        .acting_as(&alice)
        .json(json!({"name": ""}))
        .await
        .assert_redirect();
    assert_eq!(column::<String>("categories", drama, "name").await?, "Drama");
    app.put(format!("/categories/{drama}/cells"))
        .acting_as(&alice)
        .json(json!({"sort_order": "4"}))
        .await
        .assert_status(403);
    app.put(format!("/categories/{drama}/flags"))
        .acting_as(&alice)
        .json(json!({"enabled": true}))
        .await
        .assert_redirect();
    assert!(column::<bool>("categories", drama, "enabled").await?);
    app.put(format!("/categories/{drama}/flags"))
        .acting_as(&bob)
        .json(json!({"enabled": false}))
        .await
        .assert_not_found();

    let response = app
        .post("/categories/merged")
        .acting_as(&alice)
        .json(json!({"playlist_id": provider.to_string(), "name": "All", "sort_order": 5}))
        .await;
    let merged: i64 = db::table("categories")
        .filter(col("is_merged").eq(true))
        .value("id")
        .await?
        .or_abort(404)?;
    response.assert_redirect_to(format!("/categories/{merged}/edit"));
    assert_eq!(column::<String>("categories", merged, "name_internal").await?, "All");

    // Only the merged category's playlist's categories merge in
    app.post("/categories/merged-category")
        .acting_as(&alice)
        .from("/categories")
        .json(json!({"keys": [drama.to_string(), elsewhere.to_string()], "merged_category_id": merged.to_string()}))
        .await
        .assert_redirect_to("/categories");
    assert_eq!(parent(drama).await?, Some(merged));
    assert_eq!(parent(elsewhere).await?, None);
    // Managing the children replaces them
    app.post(format!("/categories/{merged}/children"))
        .acting_as(&alice)
        .from("/categories")
        .json(json!({"children": [crime.to_string()]}))
        .await
        .assert_redirect_to("/categories");
    assert_eq!(parent(drama).await?, None);
    assert_eq!(parent(crime).await?, Some(merged));
    app.post(format!("/categories/{merged}/children-table"))
        .acting_as(&alice)
        .json(json!({"search": "", "page": 1}))
        .await
        .assert_ok()
        .assert_json_path("total", 2)
        .assert_json_path("rows.0.cells.parent", "All");

    app.post("/categories/disable")
        .acting_as(&alice)
        .from("/categories")
        .json(json!({"keys": [drama.to_string()]}))
        .await
        .assert_redirect_to("/categories");
    assert!(!column::<bool>("categories", drama, "enabled").await?);
    Ok(())
}

#[laravel::test]
async fn acting_on_a_categorys_series(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<FindAndReplace>();
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider", Values::new()).await?;
    let other = playlist(&alice, "Other", Values::new()).await?;
    let drama = category(&alice, provider, "Drama", Values::new()).await?;
    let crime = category(&alice, provider, "Crime", Values::new()).await?;
    let elsewhere = category(&alice, other, "Elsewhere", Values::new()).await?;
    let old = series(
        &alice,
        provider,
        drama,
        "Old",
        Values::new().set("release_date", "1999-01-01"),
    )
    .await?;
    let new = series(
        &alice,
        provider,
        drama,
        "New",
        Values::new().set("release_date", "2020-01-01"),
    )
    .await?;
    let away = series(&alice, other, elsewhere, "Away", Values::new()).await?;

    app.post(format!("/categories/{drama}/sort-date"))
        .acting_as(&alice)
        .from("/categories")
        .json(json!({"column": "release_date", "sort": "DESC"}))
        .await
        .assert_redirect_to("/categories");
    assert_eq!(column::<Option<i32>>("series", new, "sort").await?, Some(1));
    assert_eq!(column::<Option<i32>>("series", old, "sort").await?, Some(2));

    app.post(format!("/categories/{drama}/enable-series"))
        .acting_as(&alice)
        .from("/categories")
        .await
        .assert_redirect_to("/categories");
    assert!(column::<bool>("series", old, "enabled").await?);
    assert!(column::<bool>("series", new, "enabled").await?);
    assert!(!column::<bool>("series", away, "enabled").await?);

    // A category of another playlist is skipped
    app.post("/categories/move")
        .acting_as(&alice)
        .from("/categories")
        .json(json!({"keys": [drama.to_string(), elsewhere.to_string()], "category": [crime.to_string()]}))
        .await
        .assert_redirect_to("/categories");
    assert_eq!(column::<i64>("series", old, "category_id").await?, crime);
    assert_eq!(column::<i64>("series", away, "category_id").await?, elsewhere);
    app.get(format!("/categories/{crime}/move-targets"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("0.label", "Crime")
        .assert_json_path("1.label", "Drama");

    app.post("/categories/find-replace")
        .acting_as(&alice)
        .from("/categories")
        .json(
            json!({"keys": [drama.to_string()], "use_regex": false, "find_replace": "Drama", "replace_with": "Dramas"}),
        )
        .await
        .assert_redirect_to("/categories");
    queue.assert_pushed_where::<FindAndReplace>(|job| {
        job.options.target == "categories"
            && job.options.scope.ids == Some(vec![drama])
            && job.context["job"] == "App\\Jobs\\CategoryFindAndReplace"
    });
    Ok(())
}

#[laravel::test]
async fn fetching_a_categorys_metadata(app: Application) -> laravel::Result<()> {
    let queue = queue::fake()
        .only::<ProcessSeriesMetadata>()
        .only::<RunFollowUps>()
        .only::<ReclassifyTmdbGenres>();
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider", Values::new()).await?;
    let drama = category(&alice, provider, "Drama", Values::new()).await?;
    let first = series(&alice, provider, drama, "One", Values::new().set("enabled", true)).await?;
    series(&alice, provider, drama, "Two", Values::new()).await?;
    let second = series(&alice, provider, drama, "Three", Values::new().set("enabled", true)).await?;

    app.post(format!("/categories/{drama}/process"))
        .acting_as(&alice)
        .from("/categories")
        .await
        .assert_redirect_to("/categories");
    queue.assert_pushed_where::<ProcessSeriesMetadata>(|job| {
        job.series_ids == Some(vec![first, second]) && job.sync_stream_files == Some(true) && !job.overwrite_existing
    });

    app.post("/categories/sync-strm")
        .acting_as(&alice)
        .from("/categories")
        .json(json!({"keys": [drama.to_string()]}))
        .await
        .assert_redirect_to("/categories");
    queue.assert_pushed_where::<RunFollowUps>(|job| {
        matches!(&job.steps[..], [FollowUp::SeriesStrm(scope)] if scope.ids == Some(vec![first, second]) && scope.notify)
    });

    // Without a TMDB key nothing is queued
    app.post(format!("/categories/{drama}/reclassify"))
        .acting_as(&alice)
        .from("/categories")
        .await
        .assert_redirect_to("/categories");
    queue.assert_not_pushed::<ReclassifyTmdbGenres>();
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
    app.post("/categories/reclassify")
        .acting_as(&alice)
        .from("/categories")
        .json(json!({"keys": [drama.to_string()]}))
        .await
        .assert_redirect_to("/categories");
    queue.assert_pushed_where::<ReclassifyTmdbGenres>(|job| {
        job.kind == "series" && job.playlist_id == provider && job.user_id == alice.id
    });
    app.post(format!("/categories/{drama}/fetch-tmdb"))
        .acting_as(&alice)
        .from("/categories")
        .json(json!({"overwrite_existing": true}))
        .await
        .assert_redirect_to("/categories");
    queue.assert_pushed_where::<RunFollowUps>(|job| {
        matches!(&job.steps[..], [FollowUp::TmdbLookup(lookup)]
            if lookup.scope.series_category_ids == Some(vec![json!(drama)]) && lookup.overwrite_existing)
    });
    Ok(())
}

#[laravel::test]
async fn editing_a_category(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let provider = playlist(&alice, "Provider", Values::new()).await?;
    let drama = category(&alice, provider, "Drama", Values::new()).await?;
    let comedy = category(&alice, provider, "Comedy", Values::new()).await?;
    let first = series(&alice, provider, drama, "First", Values::new().set("enabled", true)).await?;
    series(&alice, provider, drama, "Second", Values::new()).await?;
    series(&alice, provider, comedy, "Third", Values::new()).await?;

    // The category's series, without tabs, header actions or the category and playlist columns
    app.get(format!("/categories/{drama}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("groups/Edit")
        .equals("title", "Drama")
        .equals("table_title", "Series")
        .equals("form.values.name", "Drama")
        .equals("table.tabs", json!([]))
        .equals("table.pagination.total", 2)
        .equals("table.header_actions", json!([]))
        .satisfies("table.columns", |columns: Vec<serde_json::Value>| {
            !columns
                .iter()
                .any(|column| column["name"] == "category" || column["name"] == "playlist")
        })
        .satisfies("actions.0.children", |children: Vec<serde_json::Value>| {
            let names: Vec<String> = children
                .iter()
                .filter_map(|child| child["name"].as_str().map(str::to_owned))
                .collect();
            names == menu(&[])
        });
    app.get(format!("/categories/{drama}/edit?status=enabled"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.key", first.to_string());
    app.get(format!("/categories/{drama}/edit"))
        .acting_as(&bob)
        .await
        .assert_not_found();

    app.put(format!("/categories/{drama}"))
        .acting_as(&alice)
        .json(json!({"name": "Drama", "sort_order": null}))
        .await
        .assert_unprocessable();
    app.put(format!("/categories/{drama}"))
        .acting_as(&alice)
        .json(json!({"name": "Dramas", "sort_order": 4, "enabled": true, "stream_file_setting_id": null}))
        .await
        .assert_redirect();
    assert_eq!(column::<String>("categories", drama, "name").await?, "Dramas");
    assert!(column::<bool>("categories", drama, "enabled").await?);

    // A merged category lists its children, which detach back out
    let merged = category(&alice, provider, "Everything", Values::new().set("is_merged", true)).await?;
    db::table("categories")
        .filter(col("id").eq(comedy))
        .update(Values::new().set("parent_id", merged))
        .await?;
    app.get(format!("/categories/{merged}/edit"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table_title", "Merged Categories")
        .equals("table.rows.0.key", comedy.to_string())
        .equals("table.rows.0.cells.series_count", 1)
        .equals("values.children", json!([comedy.to_string()]))
        .equals("actions.0.name", "manage_children")
        .satisfies("form.tabs.0.sections.0.fields", |fields: Vec<serde_json::Value>| {
            !fields.iter().any(|field| field["name"] == "enabled")
        });
    app.post("/categories/detach")
        .acting_as(&alice)
        .json(json!({"keys": [comedy.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(parent(comedy).await?, None);
    Ok(())
}

/// A numeric sort column's value, `-1` when it's empty.
async fn sort_value(table: &str, id: i64, name: &str) -> laravel::Result<f64> {
    Ok(column::<Option<laravel::numeric::Decimal>>(table, id, name)
        .await?
        .and_then(|value| value.to_string().parse().ok())
        .unwrap_or(-1.0))
}

#[laravel::test]
async fn dragging_categories_and_their_series_into_a_new_order(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;

    // Category Auto Sort on: nothing moves
    let locked = playlist(&alice, "Locked", Values::new().set("auto_sort_categories", true)).await?;
    let fixed = category(&alice, locked, "Fixed", Values::new().set("sort_order", 2)).await?;
    let other = category(&alice, locked, "Other", Values::new().set("sort_order", 1)).await?;
    app.get(format!("/categories?activeTab={locked}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("categories/Index")
        .equals("reorder", "/categories/reorder")
        .equals("table.rows.0.sortable", false);
    app.post("/categories/reorder")
        .acting_as(&alice)
        .json(json!({"order": [fixed.to_string(), other.to_string()]}))
        .await
        .assert_forbidden();
    assert_eq!(sort_value("categories", fixed, "sort_order").await?, 2.0);

    // Category Auto Sort off: each takes a sort order the list held
    let open = playlist(&alice, "Open", Values::new().set("auto_sort_categories", false)).await?;
    let dramas = category(&alice, open, "Dramas", Values::new().set("sort_order", 3)).await?;
    let comedies = category(&alice, open, "Comedies", Values::new().set("sort_order", 7)).await?;
    app.post("/categories/reorder")
        .acting_as(&alice)
        .json(json!({"order": [comedies.to_string(), dramas.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(sort_value("categories", comedies, "sort_order").await?, 3.0);
    assert_eq!(sort_value("categories", dramas, "sort_order").await?, 7.0);

    // A category's series renumbered 1..N
    let pilot = series(&alice, open, dramas, "Pilot", Values::new().set("sort", 4)).await?;
    let finale = series(&alice, open, dramas, "Finale", Values::new().set("sort", 9)).await?;
    app.get(format!("/categories/{dramas}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("reorder", format!("/categories/{dramas}/reorder"));
    app.post(format!("/categories/{dramas}/reorder"))
        .acting_as(&alice)
        .json(json!({"order": [finale.to_string(), pilot.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(sort_value("series", finale, "sort").await?, 1.0);
    assert_eq!(sort_value("series", pilot, "sort").await?, 2.0);

    // A merged category's children renumbered 1..N
    let merged = category(&alice, open, "Merged", Values::new().set("is_merged", true)).await?;
    for child in [dramas, comedies] {
        db::table("categories")
            .filter(col("id").eq(child))
            .update(Values::new().set("parent_id", merged))
            .await?;
    }
    app.post(format!("/categories/{merged}/reorder"))
        .acting_as(&alice)
        .json(json!({"order": [comedies.to_string(), dramas.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(sort_value("categories", comedies, "sort_order").await?, 1.0);
    assert_eq!(sort_value("categories", dramas, "sort_order").await?, 2.0);

    // Someone else's categories aren't theirs to sort
    let eve = user("eve@example.com").await?;
    app.post("/categories/reorder")
        .acting_as(&eve)
        .json(json!({"order": [dramas.to_string()]}))
        .await
        .assert_not_found();
    app.post(format!("/categories/{dramas}/reorder"))
        .acting_as(&eve)
        .json(json!({"order": [pilot.to_string()]}))
        .await
        .assert_not_found();
    Ok(())
}
